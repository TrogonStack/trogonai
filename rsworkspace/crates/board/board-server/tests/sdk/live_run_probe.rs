use super::{Gateway, Store, TestAuthority, api, common};
use anyhow::Result;
use board_client::live_probe::{ProbeReply, ProbeRequest, probe_subject};
use connectrpc::Protocol;
use futures_util::StreamExt;
use reqwest::Client;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use ulid::Ulid;

/// How a stand-in worker process answers probes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Answer {
    Matching,
    StaleEpoch,
    /// Renew the lease, then answer: still the same run.
    RenewFirst,
    /// Record another terminal, then answer for the old one.
    ChangeRunFirst,
}

struct Fixture {
    http: Client,
    endpoint: String,
    owner: String,
    thread: String,
    base: String,
    nats: async_nats::Client,
    board: String,
    task: String,
}

impl Fixture {
    async fn change(&self, body: Value) -> Result<Value> {
        Ok(self
            .http
            .post(format!("{}/tasks/{}:change", self.base, self.task))
            .bearer_auth(&self.owner)
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn epoch(&self) -> Result<String> {
        Ok(self.lease().await?["epoch"].as_str().unwrap().to_owned())
    }

    async fn lease(&self) -> Result<Value> {
        let thread: Value = self
            .http
            .get(format!("{}/threads/{}", self.base, self.thread))
            .bearer_auth(&self.owner)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(thread["task"]["lease"].clone())
    }

    async fn record_run(&self, terminal: &str) -> Result<()> {
        let epoch = self.epoch().await?;
        self.change(json!({"recordLiveRun":{"epoch":epoch,"session":"session-1","liveRun":{
            "machine":"runner-a","agent":"acp-agent","liveness":"running","terminal":terminal,
        }}}))
        .await?;
        Ok(())
    }

    async fn probe(&self) -> Result<Value> {
        let response = self
            .http
            .get(format!("{}/threads/{}/live-run", self.base, self.thread))
            .bearer_auth(&self.owner)
            .send()
            .await?
            .error_for_status()?;
        assert_eq!(response.headers()["cache-control"], "private, no-store");
        Ok(response.json().await?)
    }

    /// Answer probes for the task as a worker process named `instance`.
    async fn respond(
        self: &Arc<Self>,
        instance: &str,
        answer: Arc<Mutex<Answer>>,
    ) -> Result<tokio::task::JoinHandle<()>> {
        let mut probes = self.nats.subscribe(probe_subject(&self.board, &self.task)).await?;
        self.nats.flush().await?;
        let fixture = self.clone();
        let instance = instance.to_owned();
        Ok(tokio::spawn(async move {
            while let Some(message) = probes.next().await {
                let request: ProbeRequest = serde_json::from_slice(&message.payload).unwrap();
                let mode = *answer.lock().unwrap();
                let lease = fixture.lease().await.unwrap();
                let mut epoch: u64 = lease["epoch"].as_str().unwrap().parse().unwrap();
                let holder = lease["holder"].as_str().unwrap().to_owned();
                match mode {
                    Answer::StaleEpoch => epoch -= 1,
                    Answer::RenewFirst => {
                        fixture
                            .change(json!({"renew":{"epoch":epoch.to_string(),"leaseMs":"120000"}}))
                            .await
                            .unwrap();
                    }
                    Answer::ChangeRunFirst => fixture.record_run("sandbox-terminal:lease-1:other").await.unwrap(),
                    Answer::Matching => {}
                }
                let reply = ProbeReply {
                    nonce: request.nonce,
                    board: request.board,
                    task: request.task,
                    epoch,
                    holder,
                    session: "session-1".into(),
                    machine: "runner-a".into(),
                    agent: "acp-agent".into(),
                    terminal: "sandbox-terminal:lease-1:shell".into(),
                    instance: instance.clone(),
                };
                let reply_to = message.reply.unwrap();
                fixture
                    .nats
                    .publish(reply_to, serde_json::to_vec(&reply).unwrap().into())
                    .await
                    .unwrap();
            }
        }))
    }
}

async fn ready_task(
    broker: &common::Server,
    prompt: &str,
) -> Result<(Arc<Fixture>, tokio::task::JoinHandle<std::io::Result<()>>)> {
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await)
            .await?
            .with_supervision_writes(true)
            .with_live_run_details(true),
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
    let board = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Live runs".into())),
            ..Default::default()
        })
        .await?;
    let http = Client::new();
    let base = format!("{endpoint}/v1alpha1/boards/{board}");
    let created: Value = http
        .post(format!("{base}/tasks:change"))
        .bearer_auth(&auth.owner)
        .json(&json!({"create":{"post":{"channel":"work","content":{"markdown":prompt}}}}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let thread = created["threadId"].as_str().unwrap().to_owned();
    let task = created["taskId"].as_str().unwrap().to_owned();
    let fixture = Arc::new(Fixture {
        http,
        endpoint,
        owner: auth.owner.clone(),
        thread,
        base,
        nats: broker.jetstream().await.client(),
        board: board.clone(),
        task,
    });
    Ok((fixture, server))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node, board-acp-worker, acp-host, trogonai-agent and a loopback model server"]
async fn real_agent_through_board() -> Result<()> {
    // The host and worker connect independently, so give them their own JetStream server.
    let broker = common::Server::start_dedicated().await;
    let (fixture, server) = ready_task(
        &broker,
        "Reply with exactly BOARD_OK and no other text. Do not use tools. /no_think",
    )
    .await?;
    assert_eq!(fixture.probe().await?, json!({"verified":false,"reason":"not_running"}));
    let status = std::process::Command::new("node")
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sdk/real-agent.mjs"))
        .env("BOARD_ENDPOINT", &fixture.endpoint)
        .env("BOARD_ID", &fixture.board)
        .env("BOARD_THREAD_ID", &fixture.thread)
        .env("BOARD_TOKEN", &fixture.owner)
        .env("NATS_URL", format!("nats://{}", broker.address()))
        .status()?;
    server.abort();
    anyhow::ensure!(status.success(), "local Board agent verification failed");
    Ok(())
}

#[tokio::test]
async fn live_run_is_verified_only_by_one_matching_worker_process() -> Result<()> {
    let broker = common::Server::start().await;
    let (fixture, server) = ready_task(&broker, "Run me").await?;
    let refused = |reason: &str| json!({"verified": false, "reason": reason});

    assert_eq!(fixture.probe().await?, refused("not_running"));
    fixture.change(json!({"claim":{"leaseMs":"60000"}})).await?;
    let epoch = fixture.epoch().await?;
    fixture
        .change(json!({"recordSession":{"epoch":epoch,"session":"session-1"}}))
        .await?;
    assert_eq!(fixture.probe().await?, refused("not_running"), "no live run yet");
    fixture.record_run("sandbox-terminal:lease-1:shell").await?;
    assert_eq!(fixture.probe().await?, refused("unavailable"), "no process answers");

    let answer = Arc::new(Mutex::new(Answer::Matching));
    let first = fixture.respond("process-1", answer.clone()).await?;
    let verified = fixture.probe().await?;
    assert_eq!(
        (&verified["verified"], &verified["epoch"], &verified["session"]),
        (&json!(true), &json!(fixture.epoch().await?), &json!("session-1"))
    );
    assert_eq!(
        (&verified["terminal"], &verified["instance"]),
        (&json!("sandbox-terminal:lease-1:shell"), &json!("process-1"))
    );
    *answer.lock().unwrap() = Answer::StaleEpoch;
    assert_eq!(fixture.probe().await?, refused("mismatch"));
    *answer.lock().unwrap() = Answer::RenewFirst;
    assert_eq!(
        fixture.probe().await?["verified"],
        json!(true),
        "a renewal is the same run"
    );
    *answer.lock().unwrap() = Answer::ChangeRunFirst;
    assert_eq!(
        fixture.probe().await?,
        refused("mismatch"),
        "the record changed under the probe"
    );
    fixture.record_run("sandbox-terminal:lease-1:shell").await?;

    *answer.lock().unwrap() = Answer::Matching;
    let second = fixture
        .respond("process-2", Arc::new(Mutex::new(Answer::Matching)))
        .await?;
    assert_eq!(fixture.probe().await?, refused("conflict"));
    first.abort();
    second.abort();
    server.abort();
    Ok(())
}
