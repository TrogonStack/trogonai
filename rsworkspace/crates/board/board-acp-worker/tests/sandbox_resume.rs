//! A sandboxed task taken over by a second worker, against a real sandbox
//! stack and a real agent: the second claim gets the lost claim's sandbox back
//! by the lease's name and loads the agent session recorded there.
//!
//! These need a running sandbox broker and subprocess worker on this host, the
//! lease program and the agent installed where the sandbox sees them, and a
//! model the agent reaches, so they are ignored. Run them with
//! `cargo nextest run -p board-acp-worker --test sandbox_resume --run-ignored only`
//! and:
//!
//! - `NATS_URL`: the sandbox broker's NATS, which the tasks' ACP hosts use too.
//! - `BOARD_SANDBOX_LIVE_REPO_URL`: the repository each task's workspace is
//!   cloned from. It may carry the agent's settings (`.trogonai-agent/`),
//!   since `HOME` in a subprocess sandbox is the workspace.
//! - `BOARD_SANDBOX_LIVE_ACP_HOST` and `BOARD_SANDBOX_LIVE_WORKER`: the
//!   `acp-host` and `board-acp-worker` binaries.
//! - `BOARD_SANDBOX_LIVE_WORKSPACE_ROOT`: the subprocess worker's workspace
//!   root, where the test watches the agent's work.
//! - Optional: `BOARD_SANDBOX_LIVE_TENANT` (default `dev`),
//!   `BOARD_SANDBOX_LIVE_NETWORK_POLICY` (a policy JSON file),
//!   `BOARD_SANDBOX_LIVE_ENV` (whitespace-separated `KEY=VALUE` for the agent)
//!   and `SANDBOX_API_KEY`.
//!
//! The agent's shell needs a login shell from the password database, which a
//! bubblewrap sandbox does not have (#2762); until it does, point
//! `BOARD_ACP_AGENT_COMMAND` in `BOARD_SANDBOX_LIVE_ENV` at a script that
//! writes an `/etc/passwd` line for its uid before it starts the agent.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::PathBuf;
use std::time::Duration;

use acp_nats::{AcpPrefix, Config, NatsConfig};
use axum::body::Bytes;
use board_acp_worker::{
    DEFAULT_AGENT_PORT, PermissionPolicy, SandboxRuntime, SandboxSettings, Turn, WorkerSettings, run_one_sandboxed,
};
use board_client::trogonai::board::v1alpha1 as api;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use trogon_nats::jetstream::NatsJetStreamClient;
use trogon_sandbox_client::SandboxClient;
use trogon_sandbox_contract::{NetworkPolicy, TenantId};
use trogon_std::env::{ReadEnv as _, SystemEnv};

use support::{BoardFixture, board_with_router, expire_claim, ready_task, settings, thread};

mod support;

/// How long a live turn may take, end to end.
const TURN: Duration = Duration::from_secs(600);

fn var(name: &str) -> String {
    SystemEnv
        .var(name)
        .unwrap_or_else(|_| panic!("set {name}; see this file's docs"))
}

async fn runtime() -> SandboxRuntime {
    let url = var("NATS_URL");
    let nats = async_nats::connect(&url).await.unwrap();
    let sandboxes = SandboxClient::from_client(nats.clone());
    let sandboxes = match SystemEnv.var("SANDBOX_API_KEY") {
        Ok(key) => sandboxes.with_api_key(key),
        Err(_) => sandboxes,
    };
    let network = match SystemEnv.var("BOARD_SANDBOX_LIVE_NETWORK_POLICY") {
        Ok(path) => serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap(),
        Err(_) => NetworkPolicy::DenyAll,
    };
    let env = SystemEnv.var("BOARD_SANDBOX_LIVE_ENV").unwrap_or_default();
    let env: Vec<String> = env.split_whitespace().map(str::to_owned).collect();
    let tenant = SystemEnv
        .var("BOARD_SANDBOX_LIVE_TENANT")
        .unwrap_or_else(|_| "dev".to_owned());
    let base = "board-live";
    SandboxRuntime {
        sandboxes,
        jetstream: NatsJetStreamClient::new(async_nats::jetstream::new(nats.clone())),
        nats,
        acp: Config::new(AcpPrefix::new(base).unwrap(), NatsConfig::from_url(url)),
        meter: opentelemetry::global::meter("board-acp-worker-live"),
        settings: SandboxSettings {
            tenant: TenantId::new(tenant).unwrap(),
            program: "/usr/local/bin/board-acp-lease-agent".into(),
            port: DEFAULT_AGENT_PORT,
            repo_url: var("BOARD_SANDBOX_LIVE_REPO_URL"),
            default_sha: "HEAD".into(),
            env: board_client::label_map(&env).unwrap(),
            network,
            cpu_seconds: 3600.try_into().unwrap(),
            memory_mib: 8192.try_into().unwrap(),
            ttl: Duration::from_secs(3600),
            start_timeout: Duration::from_secs(120),
            acp_host: var("BOARD_SANDBOX_LIVE_ACP_HOST").into(),
            bridge: var("BOARD_SANDBOX_LIVE_WORKER").into(),
            acp_prefix: base.into(),
            policy: PermissionPolicy::Allow,
        },
    }
}

/// A file named `name` in any sandbox workspace under the worker's root.
fn find_in_workspaces(name: &str) -> Option<PathBuf> {
    let root = PathBuf::from(var("BOARD_SANDBOX_LIVE_WORKSPACE_ROOT"));
    let mut dirs = vec![(root, 0)];
    while let Some((dir, depth)) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.file_name().is_some_and(|file| file == name) {
                return Some(path);
            }
            if depth < 5 && path.is_dir() && !path.ends_with(".git") {
                dirs.push((path, depth + 1));
            }
        }
    }
    None
}

async fn wait_for_file(name: &str) -> PathBuf {
    loop {
        if let Some(path) = find_in_workspaces(name) {
            return path;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn recorded_session(state: &api::Thread) -> Option<String> {
    state.task.as_option().and_then(|task| task.session.clone())
}

fn answers(state: &api::Thread) -> Vec<String> {
    state
        .messages
        .iter()
        .skip(1)
        .filter_map(|message| message.content.as_option())
        .map(|content| content.markdown.clone())
        .collect()
}

/// A lease long enough that the worker never renews it during a turn. The
/// tests expire it by hand.
fn live_settings(fixture: &BoardFixture) -> WorkerSettings {
    WorkerSettings {
        cwd: "/workspace".into(),
        ..settings(fixture, Duration::from_secs(600))
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// A worker's answer, held on its way to Board: the request's body, and the
/// sender that lets it through. Dropping the sender holds it for good.
type HeldAnswer = (Bytes, oneshot::Sender<()>);

/// A Board that holds every task write carrying `marker`, which only the
/// task's answer does, until the test lets it through. The other writes, the
/// session a worker records and its claim renewals, pass.
async fn board_holding_answers(marker: &'static str) -> (BoardFixture, mpsc::UnboundedReceiver<HeldAnswer>) {
    let (sender, held) = mpsc::unbounded_channel();
    let fixture = Box::pin(board_with_router(move |router| {
        router.layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let sender = sender.clone();
                async move {
                    if !request.uri().path().ends_with("/ChangeTask") {
                        return next.run(request).await;
                    }
                    let (parts, body) = request.into_parts();
                    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                    if contains(&body, marker.as_bytes()) {
                        let (pass, wait) = oneshot::channel();
                        sender.send((body.clone(), pass)).unwrap();
                        if wait.await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    }
                    next.run(axum::extract::Request::from_parts(parts, body.into())).await
                }
            },
        ))
    }))
    .await;
    (fixture, held)
}

/// Run the second claim. Its answer is held while `check` looks at the
/// workspace, which is deleted once the task completes; then the test checks
/// the task completed in the first claim's agent session.
async fn take_over(
    fixture: &BoardFixture,
    runtime: &SandboxRuntime,
    id: &str,
    session: &str,
    held: &mut mpsc::UnboundedReceiver<HeldAnswer>,
    check: impl FnOnce(),
) -> Vec<String> {
    let state = thread(fixture, id).await;
    if let Some(lease) = state.task.as_option().unwrap().lease.as_option() {
        Box::pin(expire_claim(fixture, id, lease)).await;
    }
    let stop = CancellationToken::new();
    let settings = live_settings(fixture);
    let worker = tokio::time::timeout(TURN, run_one_sandboxed(&fixture.client, runtime, &settings, &stop));
    tokio::pin!(worker);
    let pass = tokio::select! {
        result = &mut worker => panic!("the second claim ended without an answer: {result:?}"),
        answer = held.recv() => answer.unwrap().1,
    };
    check();
    pass.send(()).unwrap();
    let turn = worker.await.expect("the second claim finishes the task").unwrap();
    let state = thread(fixture, id).await;
    let answers = answers(&state);
    assert_eq!(turn, Turn::Completed { task: id.to_owned() }, "{answers:?}");
    assert_eq!(
        recorded_session(&state).as_deref(),
        Some(session),
        "the second claim opened a new session instead of loading the first one's"
    );
    answers
}

#[tokio::test]
#[ignore = "needs a sandbox stack, the lease program and a model; see the file's docs"]
async fn a_sandboxed_task_cut_off_mid_turn_resumes_in_the_same_sandbox() {
    let runtime = runtime().await;
    let (fixture, mut held) = board_holding_answers("finished").await;
    let id = ready_task(
        &fixture,
        "Do these steps in order, one shell command per step, in /workspace:\n\
         1. `echo started >> /workspace/steps.log`\n\
         2. `sleep 45`\n\
         3. `echo finished >> /workspace/steps.log`\n\
         4. Reply with only the exact output of `cat /workspace/steps.log`.\n\
         Never repeat a step that already ran.",
    )
    .await;
    let stop = CancellationToken::new();
    let settings = live_settings(&fixture);
    // The first worker is lost while the agent sleeps in step 2.
    let steps = tokio::select! {
        result = run_one_sandboxed(&fixture.client, &runtime, &settings, &stop) => {
            panic!("the first claim ended before it was cut off: {result:?}")
        }
        steps = tokio::time::timeout(TURN, wait_for_file("steps.log")) => {
            let steps = steps.expect("the agent runs step 1");
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert_eq!(std::fs::read_to_string(&steps).unwrap(), "started\n");
            steps
        }
    };
    let session = recorded_session(&thread(&fixture, &id).await).expect("the first claim records its session");

    let answers = Box::pin(take_over(&fixture, &runtime, &id, &session, &mut held, || {
        assert_eq!(
            std::fs::read_to_string(&steps).unwrap(),
            "started\nfinished\n",
            "the turn did not resume in the first claim's sandbox, or ran a step twice"
        );
    }))
    .await;
    let answer = answers.last().expect("the second claim posts an answer");
    assert!(answer.contains("finished"), "{answers:?}");
}

#[tokio::test]
#[ignore = "needs a sandbox stack, the lease program and a model; see the file's docs"]
async fn a_sandboxed_turn_that_ended_before_the_worker_was_lost_is_answered_from_the_history() {
    let runtime = runtime().await;
    let (fixture, mut held) = board_holding_answers("once").await;
    let id = ready_task(
        &fixture,
        "Run `echo once >> /workspace/ended.log` once, then reply with only the exact output of \
         `cat /workspace/ended.log`.",
    )
    .await;
    let stop = CancellationToken::new();
    let settings = live_settings(&fixture);
    // The worker is lost after the agent ended its turn, before its answer
    // reached Board.
    let lost = tokio::select! {
        result = run_one_sandboxed(&fixture.client, &runtime, &settings, &stop) => {
            panic!("the worker was not held: {result:?}")
        }
        answer = tokio::time::timeout(TURN, held.recv()) => answer.expect("the worker posts its answer").unwrap().0,
    };
    let state = thread(&fixture, &id).await;
    assert!(
        answers(&state).is_empty(),
        "the lost worker's answer never reached Board"
    );
    let session = recorded_session(&state).expect("the first claim records its session");
    let ended = find_in_workspaces("ended.log").expect("the first claim's sandbox is kept");
    assert_eq!(std::fs::read_to_string(&ended).unwrap(), "once\n");

    let answers = Box::pin(take_over(&fixture, &runtime, &id, &session, &mut held, || {
        assert_eq!(
            std::fs::read_to_string(&ended).unwrap(),
            "once\n",
            "the agent ran the ended turn again"
        );
    }))
    .await;
    let answer = answers.last().expect("the second claim posts an answer");
    assert!(
        contains(&lost, answer.trim().as_bytes()),
        "the second claim's answer is not the one the first claim's turn ended with: {answer:?}"
    );
}
