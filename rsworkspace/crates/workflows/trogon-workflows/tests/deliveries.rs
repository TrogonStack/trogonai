use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, ensure};
use serde_json::json;
use tempfile::tempdir;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_workflows::{
    activation::Event,
    journal::{Journal, QueueDecision, Start},
    recipe,
    runtime::{Request, Runner},
    stream,
};

const RECIPE: &str = r#"
name: review
inputs: {title: prompt}
on:
  github.pull_request:
    repository: example/demo
    actions: [opened]
    inputs: {title: pull_request.title}
    forks: approval
steps:
  - {type: step, id: review, agent: reviewer, prompt: "Review {{title}}", modelId: fast, effortLevel: high}
  - {type: step, id: draft, agent: editor, prompt: "Draft {{previous.output}}"}
"#;

fn delivery() -> Event {
    Event {
        source: "github.pull_request".into(),
        id: "delivery".into(),
        payload: json!({
            "action":"opened","repository":{"full_name":"example/demo","id":1},
            "pull_request":{"title":"test","head":{"repo":{"id":1},"sha":"a".repeat(40)}}
        }),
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
        approved_head: None,
    }
}

#[test]
fn lost_response_requires_evidence_and_never_dispatches_twice() -> Result<()> {
    let dir = tempdir()?;
    let file = dir.path().join("review.yaml");
    std::fs::write(&file, RECIPE)?;
    let recipe = recipe::load(&file)?;
    let path = dir.path().join("journal");
    let agent = Agent {
        interrupt: true,
        ..Default::default()
    };
    let event = delivery();
    let journal = Journal::open(&path)?;
    let error = journal
        .start(&recipe, start(&event), "v1", &agent)
        .err()
        .context("expected interruption")?;
    let message = error.to_string();
    let id = message.split_whitespace().nth(1).context("run id")?;
    drop(journal);
    let journal = Journal::open(&path)?;
    assert!(journal.start(&recipe, start(&event), "v1", &agent).is_err());
    journal.reconcile(id, "/draft", "confirmed draft")?;
    assert!(journal.reconcile(id, "/draft", "replacement").is_err());
    let outcome = journal
        .start(&recipe, start(&event), "v1", &agent)?
        .context("missing run")?;
    assert_eq!(outcome.output, "confirmed draft");
    assert!(journal.start(&recipe, start(&event), "v2", &agent).is_err());
    let mut changed = event.clone();
    changed.payload["pull_request"]["title"] = json!("different");
    assert!(journal.start(&recipe, start(&changed), "v1", &agent).is_err());
    assert_eq!(agent.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn verified_github_delivery_starts_one_run_and_is_acknowledged() -> Result<()> {
    use async_nats::jetstream::{consumer::pull, stream::Config};
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let subject = "github-example.pull_request";
    let source = js
        .create_stream(Config {
            name: "GITHUB".into(),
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
    headers.insert("X-GitHub-Event", "pull_request");
    js.publish_with_headers(subject, headers, serde_json::to_vec(&event.payload)?.into())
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
            .start(&recipe, start(&delivery), "v1", &agent)?
            .context("missing run")?;
        ensure!(outcome.output == "private draft");
        Ok(())
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(15),
        stream::consume(&js, "GITHUB", "reviews", subject, handle, true),
    )
    .await??;
    assert_eq!(consumer.info().await?.num_ack_pending, 0);
    handle(event)?;
    assert_eq!(agent.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[test]
fn queued_fork_is_pinned_to_its_host_recipe_and_delivery() -> Result<()> {
    let dir = tempdir()?;
    let file = dir.path().join("review.yaml");
    std::fs::write(&file, RECIPE)?;
    let recipe = recipe::load(&file)?;
    let journal = Journal::open(&dir.path().join("runs"))?;
    let mut event = delivery();
    event.payload["pull_request"]["head"]["repo"]["id"] = json!(2);
    event.payload["number"] = json!(123);
    let agent = Agent::default();
    let QueueDecision::Pending { id, sha } = journal.queue_if_needed(&recipe, &event, "v1")? else {
        anyhow::bail!("missing approval")
    };
    assert_eq!(sha, "a".repeat(40));
    let open = Journal::open(&dir.path().join("runs"))?.approvals()?;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].number, 123);
    assert_eq!(open[0].run_id, id);
    assert!(journal.pending(&id, &recipe, "changed").is_err());
    assert!(journal.start(&recipe, start(&event), "v1", &agent).is_err());
    let saved = journal.pending(&id, &recipe, "v1")?;
    let approved = |head: &str| {
        journal.start(
            &recipe,
            Start::Delivery {
                event: &saved,
                approved_head: Some(head),
            },
            "v1",
            &agent,
        )
    };
    assert!(approved(&"b".repeat(40)).is_err());
    assert_eq!(agent.calls.load(Ordering::SeqCst), 0);
    event.payload["pull_request"]["head"]["sha"] = json!("c".repeat(40));
    assert!(journal.queue_if_needed(&recipe, &event, "v1").is_err());
    let output = approved(&"a".repeat(40))?.context("expected approval to execute")?;
    assert_eq!(id, output.run_id);
    assert!(journal.approvals()?.is_empty());
    assert!(matches!(
        journal.queue_if_needed(&recipe, &saved, "v1")?,
        QueueDecision::Completed
    ));
    assert_eq!(agent.calls.load(Ordering::SeqCst), 2);
    Ok(())
}
