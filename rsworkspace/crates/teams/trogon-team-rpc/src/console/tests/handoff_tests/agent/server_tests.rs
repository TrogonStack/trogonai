//! Packaged team-peer handoff answered by production acp-nats-agent session/prompt handling.

use std::time::Duration;

use acp_nats::{
    AcpPrefix, AcpSessionId, ReqId, ResponseSubject, constants::SESSION_ID_HEADER, nats::commands::PromptSubject,
    wire::encode_request,
};
use agent_client_protocol::v1::schema::PromptRequest;
use anyhow::{Result, anyhow, ensure};
use async_nats::{Client, jetstream};
use futures::StreamExt;
use jsonrpc_nats::RequestId;
use tokio::{sync::oneshot, time::timeout};

use super::super::operator_tests::invoke;
use super::assignment_text;
use super::server::{SessionServer, on_local_set};
use crate::console::tests::handoff_tests::{Broker, Setup};

#[tokio::test]
#[ignore = "Bazel supplies the packaged team-peer executable"]
async fn packaged_handoff_uses_acp_nats_agent_session_prompt_over_tls() -> Result<()> {
    on_local_set(async {
        let broker = Broker::start().await?;
        let command = |caller| {
            broker
                .peer_process(caller)?
                .ok_or_else(|| anyhow!("missing peer executable"))
        };
        let service = broker.service().await?;
        let setup = Setup::new(jetstream::new(service.clone())).await?;
        let host = setup.host().await?;
        let rpc = host.register(&service).await?;
        setup.js.query_account().await?;

        let operator = acp_nats::NatsJetStreamClient::new(setup.js.clone());
        for namespace in ["checkout_lead", "checkout_reviewer"] {
            acp_nats::jetstream::provision::provision_streams(&operator, &AcpPrefix::new(namespace)?).await?;
        }
        let reviewer = SessionServer::new("session-remy");
        let lead = SessionServer::new("session-quinn");
        let (ready_reviewer, ready_reviewer_rx) = oneshot::channel();
        let (ready_lead, ready_lead_rx) = oneshot::channel();
        let (stop_reviewer, stop_reviewer_rx) = oneshot::channel();
        let (stop_lead, stop_lead_rx) = oneshot::channel();
        let reviewer_serve = {
            let reviewer = reviewer.clone();
            let nats = broker.service().await?;
            tokio::task::spawn_local(async move {
                reviewer
                    .serve(nats, "checkout_reviewer", ready_reviewer, stop_reviewer_rx)
                    .await
            })
        };
        let lead_serve = {
            let lead = lead.clone();
            let nats = broker.service().await?;
            tokio::task::spawn_local(async move { lead.serve(nats, "checkout_lead", ready_lead, stop_lead_rx).await })
        };
        timeout(Duration::from_secs(15), ready_reviewer_rx).await??;
        timeout(Duration::from_secs(15), ready_lead_rx).await??;

        // Production Session selector: subject session-remy must not accept a body for Quinn.
        reject_wrong_session(
            &broker.service().await?,
            "checkout_reviewer",
            "session-remy",
            "session-quinn",
        )
        .await?;
        ensure!(reviewer.prompts() == 0, "wrong Session must not reach the handler");
        ensure!(reviewer.models() == 0, "wrong Session must not call the model");

        // Session gate: a matching subject/body for Quinn on Remy's prefix is refused.
        reject_unbound_session(&broker.service().await?, "checkout_reviewer", "session-quinn").await?;
        ensure!(reviewer.prompts() == 0, "unbound Session must not reach the handler");
        ensure!(reviewer.models() == 0, "unbound Session must not call the model");

        let mut enroll = command("remy")?;
        enroll.arg("enroll");
        let peer = invoke(enroll, None).await?;
        let task = assignment_text().await?;
        reviewer.expect(task.clone()).await;
        let send = async || -> Result<String> {
            let mut process = command("quinn")?;
            process.args(["send", "--to", &peer, "--request-id", "acp-server-review"]);
            invoke(process, Some(&task)).await
        };
        let id = send().await?;
        assert!(!id.is_empty());
        assert_eq!(send().await?, id);

        let owner = host.clone();
        let scheduler = tokio::task::spawn_local(async move { owner.run().await });
        let mut review = command("remy")?;
        review.args(["run", "--acp-prefix", "checkout_reviewer", "--max-turns", "1"]);
        ensure!(invoke(review, None).await?.is_empty(), "review emitted private output");
        ensure!(reviewer.prompts() == 1, "reviewer ACP server must answer one prompt");
        ensure!(
            reviewer.models() == 1,
            "reviewer model must run once for the bound Session"
        );
        let reply = reviewer.last_reply().await?;

        lead.expect(reply).await;
        let mut lead_worker = command("quinn")?;
        lead_worker.args(["run", "--acp-prefix", "checkout_lead", "--max-turns", "1"]);
        ensure!(
            invoke(lead_worker, None).await?.is_empty(),
            "lead emitted private output"
        );
        ensure!(lead.prompts() == 1, "lead ACP server must answer one prompt");
        ensure!(lead.models() == 1, "lead model must run once for the bound Session");
        lead.last_reply().await?;

        let activity = timeout(Duration::from_secs(15), async {
            loop {
                let activity = setup.activity(&host).await?;
                if activity.entries.len() == 2
                    && activity
                        .entries
                        .iter()
                        .all(|entry| entry.status.as_deref() == Some("acknowledged"))
                {
                    return Ok::<_, anyhow::Error>(activity);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await??;
        assert_eq!(
            activity
                .entries
                .iter()
                .filter(|entry| entry.reply_to.as_deref() == Some(&id))
                .count(),
            1,
            "correlated reply must acknowledge the original handoff"
        );

        let _ = stop_reviewer.send(());
        let _ = stop_lead.send(());
        reviewer_serve
            .await
            .map_err(|error| anyhow!("reviewer server join: {error}"))??;
        lead_serve
            .await
            .map_err(|error| anyhow!("lead server join: {error}"))??;
        scheduler.abort();
        let _ = scheduler.await;
        rpc.stop().await.map_err(|_| anyhow!("stop"))?;
        Ok(())
    })
    .await
}

const WAIT: Duration = Duration::from_secs(15);

/// Publish a prompt whose body names another Session than the subject. The
/// production server must refuse it before the handler runs.
async fn reject_wrong_session(nats: &Client, namespace: &str, subject_session: &str, body_session: &str) -> Result<()> {
    let reply = publish_prompt(nats, namespace, subject_session, body_session).await?;
    let code = error_code(&reply)?;
    ensure!(
        code == "-32602",
        "expected invalid params for wrong Session, got {code}"
    );
    let body = String::from_utf8_lossy(&reply.payload);
    ensure!(
        body.contains("does not match subject session id"),
        "missing Session selector refusal"
    );
    Ok(())
}

/// Publish a well-formed prompt for `other` on `namespace`. The Session-bound
/// gate must refuse it before the model runs.
async fn reject_unbound_session(nats: &Client, namespace: &str, other: &str) -> Result<()> {
    let reply = publish_prompt(nats, namespace, other, other).await?;
    let code = error_code(&reply)?;
    ensure!(
        code == "-32602",
        "expected invalid params for unbound Session, got {code}"
    );
    let body = String::from_utf8_lossy(&reply.payload);
    ensure!(
        body.contains("is not admitted on this agent"),
        "missing Session admission refusal"
    );
    Ok(())
}

async fn publish_prompt(
    nats: &Client,
    namespace: &str,
    subject_session: &str,
    body_session: &str,
) -> Result<async_nats::Message> {
    let prefix = AcpPrefix::new(namespace)?;
    let session = AcpSessionId::new(subject_session)?;
    let js = jetstream::new(nats.clone());
    let mut replies = nats.subscribe(ResponseSubject::new(&prefix, &session)).await?;
    nats.flush().await?;
    let req_id = ReqId::new();
    let request = PromptRequest::new(body_session.to_owned(), Vec::new());
    let encoded = encode_request(
        "session/prompt",
        RequestId::String(req_id.as_str().to_owned()),
        &request,
    )?;
    let mut headers = encoded.headers;
    headers.insert(SESSION_ID_HEADER, session.as_str());
    js.publish_with_headers(PromptSubject::new(&prefix, &session), headers, encoded.body)
        .await?
        .await?;
    timeout(WAIT, replies.next())
        .await?
        .ok_or_else(|| anyhow!("missing Session refusal"))
}

fn error_code(reply: &async_nats::Message) -> Result<String> {
    reply
        .headers
        .as_ref()
        .and_then(|headers| headers.get("Jsonrpc-Error-Code"))
        .map(|value| value.as_str().to_owned())
        .ok_or_else(|| anyhow!("missing JSON-RPC error code"))
}
