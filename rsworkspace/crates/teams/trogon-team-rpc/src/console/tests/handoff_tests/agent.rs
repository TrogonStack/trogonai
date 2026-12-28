//! Deterministic ACP reviewer on a live broker. No Peer calls are made here.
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

const PREFIX: &str = "checkout_reviewer";
const SESSION: &str = "session-remy";

pub(super) async fn start(client: Client, agent: Client) -> Result<(AcpTurn, JoinHandle<Result<String>>)> {
    let js = jetstream::new(agent.clone());
    let prefix = AcpPrefix::new(PREFIX)?;
    let session = AcpSessionId::new(SESSION)?;
    provision_streams(&NatsJetStreamClient::new(js.clone()), &prefix).await?;
    let mut prompts = agent.subscribe(PromptSubject::new(&prefix, &session)).await?;
    agent.flush().await?;
    let turn = AcpTurn::connect(client, PREFIX, SESSION).await?;
    let task = tokio::spawn(async move {
        let request = tokio::time::timeout(Duration::from_secs(15), prompts.next())
            .await?
            .ok_or_else(|| anyhow!("reviewer disconnected"))?;
        let headers = request.headers.unwrap_or_default();
        let prompt: PromptRequest = decode_request_params("session/prompt", &headers, &request.payload)?;
        ensure!(prompt.session_id.to_string() == SESSION, "unexpected Session");
        let task = prompt
            .prompt
            .iter()
            .find_map(|block| match block {
                ContentBlock::Text(text) if text.text.contains("payment retry") => Some(&text.text),
                _ => None,
            })
            .ok_or_else(|| anyhow!("missing assignment"))?;
        ensure!(task.contains("timeout"), "missing timeout condition");
        let reply = format!(
            "Require an idempotency key for payment retry. Review {}",
            uuid::Uuid::new_v4()
        );
        let proxy = NatsClientProxy::new(agent, session.clone(), prefix.clone(), Duration::from_secs(3));
        proxy
            .session_notification(SessionNotification::new(
                SESSION,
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
    });
    Ok((turn, task))
}
