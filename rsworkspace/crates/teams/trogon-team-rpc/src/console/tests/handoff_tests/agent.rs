//! ACP participants on a live broker. No Peer calls are made here.
mod model;

pub(super) use model::assignment_text;
use std::time::Duration;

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
use tokio::task::JoinHandle;
use trogon_team_rpc::AcpTurn;

pub(super) async fn review_prompt(agent: Client) -> Result<JoinHandle<Result<String>>> {
    responder(
        agent,
        "checkout_reviewer",
        "session-remy",
        "Review the payment retry after a timeout".into(),
    )
    .await
}

pub(super) async fn interrupt_worker(agent: Client, command: &mut tokio::process::Command) -> Result<()> {
    use std::process::Stdio;
    let prefix = AcpPrefix::new("checkout_reviewer")?;
    let session = AcpSessionId::new("session-remy")?;
    provision_streams(&NatsJetStreamClient::new(jetstream::new(agent.clone())), &prefix).await?;
    let mut prompts = agent.subscribe(PromptSubject::new(&prefix, &session)).await?;
    agent.flush().await?;
    // Withhold the ACP answer so the first worker dies after presentation,
    // before it can commit a reply or acknowledge the assignment.
    let mut worker = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    tokio::time::timeout(Duration::from_secs(15), prompts.next())
        .await?
        .ok_or_else(|| anyhow!("prompt subscription closed"))?;
    worker.kill().await?;
    prompts.unsubscribe().await?;
    agent.flush().await?;
    Ok(())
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

pub(super) async fn responder(
    agent: Client,
    namespace: &'static str,
    native_id: &'static str,
    expected: String,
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
        let text = prompt
            .prompt
            .iter()
            .find_map(|block| match block {
                ContentBlock::Text(text) => Some(&text.text),
                _ => None,
            })
            .ok_or_else(|| anyhow!("missing assignment"))?;
        ensure!(text.contains("untrusted"), "missing trust boundary");
        let payload: serde_json::Value =
            serde_json::from_str(text.lines().last().ok_or_else(|| anyhow!("missing peer frame"))?)?;
        ensure!(
            payload["messages"][0]["text"].as_str() == Some(expected.as_str()),
            "unexpected peer text"
        );
        let reply = model::respond(native_id, text).await?;
        let proxy = NatsClientProxy::new(agent, session.clone(), prefix.clone(), Duration::from_secs(3));
        proxy
            .session_notification(SessionNotification::new(
                native_id,
                SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(reply.clone()))),
            ))
            .await?;
        let answer = encode_success(
            response_id_from_request_headers(&headers),
            &PromptResponse::new(StopReason::EndTurn),
        )?;
        js.publish_with_headers(ResponseSubject::new(&prefix, &session), answer.headers, answer.body)
            .await?
            .await?;
        Ok(reply)
    }))
}
