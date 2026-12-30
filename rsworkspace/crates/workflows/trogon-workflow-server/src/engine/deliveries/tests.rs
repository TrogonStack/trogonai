use super::{ContextRejected, Engine, Event};
use crate::{
    Source, Subscription,
    api::{SaveWorkflowRequest, StartRunRequest},
    ingress,
};
use anyhow::Result;
use async_nats::jetstream::{consumer::pull, stream::Config};
use serde_json::json;
use std::{env::VarError, path::Path, sync::Arc, time::Duration};
use tempfile::tempdir;
use tokio::{sync::mpsc, time::timeout};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::env::ReadEnv;
use trogon_workflows::stream;

fn engine(root: &Path) -> Result<Engine> {
    Engine::open(root, "tenant", serde_json::from_str("{}")?, "unused".into(), None)
}

fn parallel_run(engine: &Engine) -> Result<String> {
    let workflow = engine.catalog.save(
        "owner",
        SaveWorkflowRequest {
            name: "pair".into(),
            recipe: r#"name: pair
steps:
  - type: parallel
    id: group
    joinPolicy: all
    branches:
      - {type: watch, id: a, handler: command, config: {command: external}}
      - {type: watch, id: b, handler: command, config: {command: external}}
"#
            .into(),
            ..Default::default()
        },
    )?;
    let run = engine.catalog.start(
        "operator",
        StartRunRequest {
            name: workflow.name,
            revision: workflow.revision,
            request_id: "manual".into(),
            inputs_json: "{}".into(),
            ..Default::default()
        },
    )?;
    assert!(engine.tick()?);
    assert_eq!(engine.catalog.read(&run.id)?.status, "waiting");
    Ok(run.id)
}

#[tokio::test]
async fn busy_parallel_watch_redelivers_only_valid_pending_signals() -> Result<()> {
    let root = tempdir()?;
    let engine = engine(root.path())?;
    let id = parallel_run(&engine)?;
    let pending = engine.journal.inspect(&id)?.pending;
    assert_eq!(pending.len(), 2);
    let signal = |index: usize| Event {
        source: "watch.command".into(),
        id: format!("answer-{index}"),
        approval: None,
        payload: json!({"run_id":id, "occurrence":pending[index].occurrence, "revision":pending[index].revision,
            "outcome":"terminal-state", "payload":"ready"}),
    };
    engine.deliver(signal(0))?;
    let mut stale = signal(1);
    stale.payload["revision"] = json!("stale");
    assert!(engine.deliver(stale).unwrap_err().is::<ContextRejected>());
    assert!(
        engine
            .deliver(Event {
                source: "watch.github-pr".into(),
                ..signal(1)
            })
            .unwrap_err()
            .is::<ContextRejected>()
    );

    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let subject = "events.watches";
    let source = js
        .create_stream(Config {
            name: "WATCHES".into(),
            subjects: vec![subject.into()],
            ..Default::default()
        })
        .await?;
    let mut consumer = source
        .create_consumer(pull::Config {
            durable_name: Some("pair".into()),
            filter_subject: subject.into(),
            ack_wait: Duration::from_secs(60),
            ..Default::default()
        })
        .await?;
    let second = signal(1);
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(async_nats::header::NATS_MESSAGE_ID, second.id.as_str());
    js.publish_with_headers(subject, headers, serde_json::to_vec(&second)?.into())
        .await?
        .await?;
    let consume = || {
        stream::consume(
            &js,
            stream::Subscription {
                stream: "WATCHES",
                consumer: "pair",
                subject,
                claim_bucket: None,
            },
            engine.connector.as_ref(),
            |event| engine.deliver(event),
            true,
        )
    };
    timeout(Duration::from_secs(15), consume()).await??;
    assert_eq!(
        consumer.info().await?.num_ack_pending,
        1,
        "busy delivery must remain pending"
    );
    assert!(engine.tick()?);
    assert_eq!(engine.catalog.read(&id)?.status, "waiting");
    timeout(Duration::from_secs(15), consume()).await??;
    assert_eq!(consumer.info().await?.num_ack_pending, 0);
    assert!(engine.tick()?);
    assert_eq!(engine.catalog.read(&id)?.status, "completed");
    engine.deliver(second)?;
    assert!(!engine.tick()?);
    Ok(())
}

struct InvalidConnection(mpsc::UnboundedSender<()>);

impl ReadEnv for InvalidConnection {
    fn var(&self, key: &str) -> Result<String, VarError> {
        if key == "NATS_TLS_DISABLED" {
            self.0.send(()).unwrap();
            return Ok("invalid".into());
        }
        Err(VarError::NotPresent)
    }
}

#[tokio::test]
async fn ingress_setup_failure_retries_while_runs_remain_available() -> Result<()> {
    let root = tempdir()?;
    let engine = Arc::new(engine(root.path())?);
    let (sender, mut attempts) = mpsc::unbounded_channel();
    let env = InvalidConnection(sender);
    let subscription = Subscription {
        stream: "events".into(),
        consumer: "tenant".into(),
        subject: "events.watches".into(),
        claim_bucket: None,
    };
    let probe = async {
        attempts.recv().await.expect("first connection");
        let id = parallel_run(&engine)?;
        attempts.recv().await.expect("second connection");
        assert_eq!(engine.catalog.read(&id)?.status, "waiting");
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        result = ingress(engine.clone(), Some(Source::Events(&subscription)), &env) => panic!("ingress stopped the service: {result:?}"),
        result = timeout(Duration::from_secs(15), probe) => result?,
    }
}
