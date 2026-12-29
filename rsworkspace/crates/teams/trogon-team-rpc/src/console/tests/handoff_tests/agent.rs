//! ACP participants on a live broker. No Peer calls are made here.
mod model;
mod sandbox_create_tests;
mod server;
mod server_tests;

pub(super) use model::assignment_text;
use std::{process::Stdio, time::Duration};
use trogon_sandbox_contract::LeaseId;

use acp_nats::{
    AcpPrefix, AcpSessionId, ClientHandler, NatsClientProxy, NatsJetStreamClient, ResponseSubject,
    jetstream::provision::provision_streams,
    nats::commands::PromptSubject,
    wire::{decode_request_params, encode_success, response_id_from_request_headers},
};
use agent_client_protocol::v1::schema::{
    ContentBlock, ContentChunk, PromptRequest, PromptResponse, SessionNotification, SessionUpdate, StopReason,
};
use anyhow::{Result, anyhow, ensure};
use async_nats::{Client, jetstream};
use futures::StreamExt;
use tokio::{sync::oneshot, task::JoinHandle};
use trogon_team_rpc::AcpTurn;

/// Separate from Team/Peer fixture buckets. Holds one synthetic tool effect per
/// scoped key so a replacement worker can observe a create conflict.
const EFFECT_BUCKET: &str = "TEAM_TOOL_EFFECTS";
const EFFECT_TENANT: &str = "demo";
const EFFECT_ACTION: &str = "payment-retry";
/// Opaque marker for the synthetic operation. Not peer text or secrets.
const EFFECT_VALUE: &[u8] = b"1";

// A test can hold an ACP answer until it has probed the replacement claim.
type BeforeAnswer = oneshot::Sender<oneshot::Sender<()>>;

/// Replacement turn that re-checks both the synthetic KV effect and the
/// production sandbox create ledger under the same peer message id.
pub(super) struct EffectRetry {
    pub message_id: String,
    pub sandbox: LeaseId,
}

pub(super) async fn review_prompt(
    agent: Client,
    retry: Option<EffectRetry>,
    before_answer: Option<BeforeAnswer>,
) -> Result<JoinHandle<Result<String>>> {
    respond_with_effect_retry(
        agent,
        "checkout_reviewer",
        "session-remy",
        "Review the payment retry after a timeout".into(),
        retry,
        before_answer,
    )
    .await
}

pub(super) async fn interrupt_worker(
    agent: Client,
    command: &mut tokio::process::Command,
    expected_id: &str,
) -> Result<LeaseId> {
    let js = jetstream::new(agent.clone());
    let prefix = AcpPrefix::new("checkout_reviewer")?;
    let session = AcpSessionId::new("session-remy")?;
    provision_streams(&NatsJetStreamClient::new(js.clone()), &prefix).await?;
    let mut prompts = agent.subscribe(PromptSubject::new(&prefix, &session)).await?;
    agent.flush().await?;
    // Withhold the ACP answer so the first worker dies after presentation,
    // before it can commit a reply or acknowledge the assignment.
    let mut worker = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let request = tokio::time::timeout(Duration::from_secs(15), prompts.next())
        .await?
        .ok_or_else(|| anyhow!("prompt subscription closed"))?;
    let headers = request.headers.unwrap_or_default();
    let prompt: PromptRequest = decode_request_params("session/prompt", &headers, &request.payload)?;
    ensure!(prompt.session_id.to_string() == "session-remy", "unexpected Session");
    let key = effect_key(&prompt, expected_id)?;
    // Commit the synthetic external effect before killing the worker so a
    // replacement turn retries the same scoped operation against durable state.
    let store = js
        .create_key_value(jetstream::kv::Config {
            bucket: EFFECT_BUCKET.into(),
            history: 1,
            ..Default::default()
        })
        .await?;
    assert_eq!(store.create(&key, EFFECT_VALUE.into()).await?, 1);
    // Production broker create under the same scoped operation id. Succeeds
    // before the kill so a replacement can prove argument-bound replay.
    let sandbox = sandbox_create_tests::begin(&js, effect_message_id(&prompt)?).await?;
    worker.kill().await?;
    prompts.unsubscribe().await?;
    agent.flush().await?;
    Ok(sandbox)
}

// The effect itself is an atomic create. A marker written separately after
// performing an action would not close the crash window.
async fn retry_effect(js: &jetstream::Context, prompt: &PromptRequest, retry: &EffectRetry) -> Result<()> {
    let key = effect_key(prompt, &retry.message_id)?;
    let store = js.get_key_value(EFFECT_BUCKET).await?;
    assert!(matches!(
        store.create(&key, EFFECT_VALUE.into()).await,
        Err(error) if error.kind() == jetstream::kv::CreateErrorKind::AlreadyExists
    ));
    let entry = store
        .entry(&key)
        .await?
        .ok_or_else(|| anyhow!("missing durable effect"))?;
    assert_eq!(entry.operation, jetstream::kv::Operation::Put);
    assert_eq!(entry.revision, 1);
    assert_eq!(entry.value.as_ref(), EFFECT_VALUE);
    let mut keys = store.keys().await?;
    assert_eq!(keys.next().await.transpose()?, Some(key));
    assert!(keys.next().await.is_none());
    sandbox_create_tests::retry(js, effect_message_id(prompt)?, &retry.sandbox).await
}

pub(super) async fn reviewer(
    client: Client,
    agent: Client,
    expected: String,
) -> Result<(AcpTurn, JoinHandle<Result<String>>)> {
    participant(client, agent, "checkout_reviewer", "session-remy", expected).await
}

pub(super) async fn lead(
    client: Client,
    agent: Client,
    expected: String,
) -> Result<(AcpTurn, JoinHandle<Result<String>>)> {
    participant(client, agent, "checkout_lead", "session-quinn", expected).await
}

pub(super) async fn sage(
    client: Client,
    agent: Client,
    expected: String,
) -> Result<(AcpTurn, JoinHandle<Result<String>>)> {
    participant(client, agent, "checkout_sage", "session-sage", expected).await
}

async fn participant(
    client: Client,
    agent: Client,
    namespace: &'static str,
    native_id: &'static str,
    expected: String,
) -> Result<(AcpTurn, JoinHandle<Result<String>>)> {
    let task = responder(agent, namespace, native_id, expected).await?;
    let turn = AcpTurn::connect(client, namespace, native_id).await?;
    Ok((turn, task))
}

/// Serve one review on an independently permissioned ACP connection.
/// The operator preprovisions streams before the responder starts.
pub(super) async fn with_review_server<T>(
    client: Client,
    task: &str,
    review: impl Future<Output = Result<T>>,
) -> Result<(String, T)> {
    server::on_local_set(async {
        let reviewer = server::SessionServer::new("session-remy");
        reviewer.expect(task.to_owned()).await;
        let (ready, started) = oneshot::channel();
        let (stop, stopped) = oneshot::channel();
        let serving = tokio::task::spawn_local(reviewer.clone().serve(client, "checkout_reviewer", ready, stopped));
        tokio::time::timeout(Duration::from_secs(15), started).await??;
        let result = review.await;
        let _ = stop.send(());
        tokio::time::timeout(Duration::from_secs(15), serving).await???;
        let output = result?;
        assert_eq!(reviewer.prompts(), 1);
        assert_eq!(reviewer.models(), 1);
        let reply = reviewer.last_reply().await?;
        ensure!(!reply.trim().is_empty(), "empty review");
        Ok((reply, output))
    })
    .await
}

pub(super) async fn responder(
    agent: Client,
    namespace: &'static str,
    native_id: &'static str,
    expected: String,
) -> Result<JoinHandle<Result<String>>> {
    respond_with_effect_retry(agent, namespace, native_id, expected, None, None).await
}

async fn respond_with_effect_retry(
    agent: Client,
    namespace: &'static str,
    native_id: &'static str,
    expected: String,
    retry: Option<EffectRetry>,
    before_answer: Option<BeforeAnswer>,
) -> Result<JoinHandle<Result<String>>> {
    let js = jetstream::new(agent.clone());
    let prefix = AcpPrefix::new(namespace)?;
    let session = AcpSessionId::new(native_id)?;
    provision_streams(&NatsJetStreamClient::new(js.clone()), &prefix).await?;
    let mut prompts = agent.subscribe(PromptSubject::new(&prefix, &session)).await?;
    agent.flush().await?;
    Ok(tokio::spawn(async move {
        let request = tokio::time::timeout(Duration::from_secs(15), prompts.next())
            .await?
            .ok_or_else(|| anyhow!("participant disconnected"))?;
        let headers = request.headers.unwrap_or_default();
        let prompt: PromptRequest = decode_request_params("session/prompt", &headers, &request.payload)?;
        ensure!(prompt.session_id.to_string() == native_id, "unexpected Session");
        let text = prompt_text(&prompt)?;
        ensure!(text.contains("untrusted"), "missing trust boundary");
        let payload: serde_json::Value =
            serde_json::from_str(text.lines().last().ok_or_else(|| anyhow!("missing peer frame"))?)?;
        ensure!(
            payload["messages"][0]["text"].as_str() == Some(expected.as_str()),
            "unexpected peer text"
        );
        if let Some(retry) = retry {
            retry_effect(&js, &prompt, &retry).await?;
        }
        if let Some(ready) = before_answer {
            let (resume, wait) = oneshot::channel();
            ready.send(resume).map_err(|_| anyhow!("claim observer dropped"))?;
            wait.await?;
        }
        answer_turn(&agent, &prefix, &session, &headers, text).await
    }))
}

pub(super) async fn answer_turn(
    agent: &Client,
    prefix: &AcpPrefix,
    session: &AcpSessionId,
    headers: &async_nats::HeaderMap,
    text: &str,
) -> Result<String> {
    let native_id = session.as_str();
    let js = jetstream::new(agent.clone());
    let reply = model::respond(native_id, text).await?;
    let proxy = NatsClientProxy::new(agent.clone(), session.clone(), prefix.clone(), Duration::from_secs(3));
    proxy
        .session_notification(SessionNotification::new(
            native_id.to_owned(),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(reply.clone()))),
        ))
        .await?;
    let answer = encode_success(
        response_id_from_request_headers(headers),
        &PromptResponse::new(StopReason::EndTurn),
    )?;
    js.publish_with_headers(ResponseSubject::new(prefix, session), answer.headers, answer.body)
        .await?
        .await?;
    Ok(reply)
}

fn effect_message_id(prompt: &PromptRequest) -> Result<&str> {
    let meta = prompt.meta.as_ref().ok_or_else(|| anyhow!("missing prompt meta"))?;
    let top = meta.get("message_id").and_then(|value| value.as_str());
    let peer = meta
        .get("peer")
        .and_then(|value| value.get("message_id"))
        .and_then(|value| value.as_str());
    ensure!(top.is_some() && top == peer, "unexpected ACP message identity");
    top.ok_or_else(|| anyhow!("missing ACP message identity"))
}

fn effect_key(prompt: &PromptRequest, expected_id: &str) -> Result<String> {
    let message_id = effect_message_id(prompt)?;
    ensure!(
        !expected_id.is_empty() && message_id == expected_id,
        "unexpected ACP message identity"
    );
    Ok([
        hex::encode(EFFECT_TENANT),
        hex::encode(EFFECT_ACTION),
        hex::encode(expected_id),
    ]
    .join("."))
}

fn prompt_text(prompt: &PromptRequest) -> Result<&str> {
    prompt
        .prompt
        .iter()
        .find_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .ok_or_else(|| anyhow!("missing assignment"))
}

/// Product `review-cycle` deadline in `team-peer` (`cycle.rs`).
pub(super) const CYCLE_DEADLINE_SECS: u64 = 300;
/// One second past the ten-second connector lease before a replacement lead may attach.
pub(super) const CYCLE_RESTART_SECS: u64 = 11;
/// Multi-turn packaged cycle wall budget under real inference: product deadline plus restart.
pub(super) const CYCLE_BUDGET: Duration = Duration::from_secs(CYCLE_DEADLINE_SECS + CYCLE_RESTART_SECS);

// Return the observed input/output pairs so the test can prove each turn
// consumed the actual preceding answer, even with a nondeterministic model.
pub(super) async fn cycle_responder(
    agent: Client,
    namespace: &'static str,
    native_id: &'static str,
    turns: usize,
) -> Result<JoinHandle<Result<Vec<(String, String)>>>> {
    let js = jetstream::new(agent.clone());
    let prefix = AcpPrefix::new(namespace)?;
    let session = AcpSessionId::new(native_id)?;
    provision_streams(&NatsJetStreamClient::new(js.clone()), &prefix).await?;
    let mut prompts = agent.subscribe(PromptSubject::new(&prefix, &session)).await?;
    agent.flush().await?;
    Ok(tokio::spawn(async move {
        let mut exchanges = Vec::new();
        for turn in 1..=turns {
            let request = tokio::time::timeout(CYCLE_BUDGET, prompts.next())
                .await
                .map_err(|_| anyhow!("ACP session {native_id} timed out waiting for turn {turn}/{turns}"))?
                .ok_or_else(|| anyhow!("ACP session {native_id} disconnected before turn {turn}/{turns}"))?;
            let headers = request.headers.unwrap_or_default();
            let prompt: PromptRequest = decode_request_params("session/prompt", &headers, &request.payload)?;
            ensure!(prompt.session_id.to_string() == native_id, "unexpected Session");
            let text = prompt_text(&prompt)?;
            ensure!(text.contains("untrusted"), "missing trust boundary");
            let payload: serde_json::Value =
                serde_json::from_str(text.lines().last().ok_or_else(|| anyhow!("missing peer frame"))?)?;
            let body = payload["messages"][0]["text"]
                .as_str()
                .ok_or_else(|| anyhow!("missing peer text"))?;
            let reply = answer_turn(&agent, &prefix, &session, &headers, text).await?;
            exchanges.push((body.to_owned(), reply));
        }
        Ok(exchanges)
    }))
}
