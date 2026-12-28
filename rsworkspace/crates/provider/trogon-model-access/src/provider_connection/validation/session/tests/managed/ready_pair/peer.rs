//! Packaged Peer invoke helper and ACP responders for paired Ready handoff tests.

#[path = "../../../../../../../../../teams/trogon-team-rpc/src/console/tests/handoff_tests/agent/model.rs"]
mod model;

use std::{process::Stdio, time::Duration};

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
use futures_util::StreamExt;
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

/// Synthetic author assignment used as the first Peer handoff body.
pub(super) async fn assignment_text() -> Result<String> {
    model::assignment_text().await
}

/// Run a packaged Peer with a bounded wait. Returns trimmed stdout only on success.
pub(super) async fn invoke(mut command: Command, input: Option<&str>) -> Result<String> {
    let mut process = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = process.stdin.take().ok_or_else(|| anyhow!("missing peer stdin"))?;
    if let Some(text) = input {
        stdin.write_all(text.as_bytes()).await?;
    }
    drop(stdin);
    let output = match timeout(Duration::from_secs(115), process.wait_with_output()).await {
        Ok(output) => output?,
        Err(_) => return Err(anyhow!("packaged peer command exceeded 115s deadline")),
    };
    ensure!(output.status.success(), "peer command failed: {}", output.status);
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

/// Register the ACP session for `caller`, run one packaged Peer turn, and return the
/// exact review text that a subsequent turn must expect.
pub(super) async fn turn(agent: Client, mut worker: Command, caller: &str, expected: String) -> Result<String> {
    let (namespace, native_id) = match caller {
        "remy" => ("checkout_reviewer", "session-remy"),
        "quinn" => ("checkout_lead", "session-quinn"),
        other => return Err(anyhow!("unsupported peer caller {other}")),
    };
    let js = jetstream::new(agent.clone());
    let prefix = AcpPrefix::new(namespace)?;
    let session = AcpSessionId::new(native_id)?;
    provision_streams(&NatsJetStreamClient::new(js), &prefix).await?;
    let mut prompts = agent.subscribe(PromptSubject::new(&prefix, &session)).await?;
    agent.flush().await?;
    let answer = async {
        let request = timeout(Duration::from_secs(15), prompts.next())
            .await?
            .ok_or_else(|| anyhow!("ACP participant disconnected"))?;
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
        answer_turn(&agent, &prefix, &session, &headers, text).await
    };
    worker.args(["run", "--acp-prefix", namespace, "--max-turns", "1"]);
    let (reply, output) = tokio::try_join!(answer, invoke(worker, None))?;
    ensure!(output.is_empty(), "peer emitted private output");
    Ok(reply)
}

async fn answer_turn(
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
