//! Live packaged worker: on-demand ACP review elicitation while a prompt is open.

use super::super::*;
use super::{agent, peer_command, pending_input};
use crate::console::tests::handoff_tests::broker::ReviewerGrants;
use acp_nats::{
    AcpPrefix, AcpSessionId, ClientHandler as _, NatsClientProxy, jetstream::provision::provision_streams,
    nats::commands::PromptSubject, wire::decode_request_params,
};
use agent_client_protocol::v1::schema::{
    ContentBlock, CreateElicitationRequest, ElicitationAcceptAction, ElicitationAction, ElicitationContentValue,
    ElicitationFormMode, ElicitationSchema, ElicitationSessionScope, PromptRequest, StringPropertySchema,
};
use anyhow::{anyhow, ensure};
use futures::StreamExt;
use serde_json::Value;
use trogon_nats::jetstream::NatsJetStreamClient;

const META_REVIEW_NONCE: &str = "trogonai/reviewNonce";
const REVIEW_MESSAGE: &str = "Choose a review focus";
const FOCUS: &str = "focus";
const FOCUS_VALUES: [&str; 3] = ["correctness", "security", "performance"];
const SESSION: &str = "session-remy";
const ACP_PREFIX: &str = "checkout_reviewer";

fn review_schema() -> ElicitationSchema {
    ElicitationSchema::new().property(
        FOCUS,
        StringPropertySchema::new().enum_values(FOCUS_VALUES.map(str::to_owned).to_vec()),
        true,
    )
}

fn review_request(nonce: &str) -> CreateElicitationRequest {
    let mut meta = serde_json::Map::new();
    meta.insert(META_REVIEW_NONCE.to_owned(), Value::String(nonce.to_owned()));
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(SESSION), review_schema());
    CreateElicitationRequest::new(mode, REVIEW_MESSAGE).meta(meta)
}

fn review_nonce(prompt: &PromptRequest) -> Result<&str> {
    let meta = prompt.meta.as_ref().ok_or_else(|| anyhow!("missing prompt meta"))?;
    meta.get(META_REVIEW_NONCE)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("missing prompt review nonce"))
}

fn accepted_focus(action: &ElicitationAction) -> Result<&str> {
    match action {
        ElicitationAction::Accept(ElicitationAcceptAction {
            content: Some(content), ..
        }) => match content.get(FOCUS) {
            Some(ElicitationContentValue::String(value)) => Ok(value.as_str()),
            _ => Err(anyhow!("missing focus in elicitation accept")),
        },
        other => Err(anyhow!("expected elicitation accept, got {other:?}")),
    }
}

#[tokio::test]
async fn packaged_on_demand_review_elicitation_accepts_security_once() -> Result<()> {
    let Some((broker, agent)) = Broker::packaged_review_grants(ReviewerGrants::OnDemandInput).await? else {
        return Ok(());
    };
    let Some(mut enroll) = broker.peer_process("remy")? else {
        return Ok(());
    };
    let command = |caller| {
        broker
            .peer_process(caller)?
            .ok_or_else(|| anyhow!("missing peer executable"))
    };
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let grants = inventory(&setup).await?;
    let host = setup.input_host().await?;
    let server = host.register(&service).await?;
    let input_server = host.register_session_input(&service).await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;
    grant(&grants, &operator).await?;
    let app = operator.router(&setup, &host);
    let prefix = AcpPrefix::new(ACP_PREFIX)?;
    let session = AcpSessionId::new(SESSION)?;
    provision_streams(&NatsJetStreamClient::new(setup.js.clone()), &prefix).await?;
    let mut prompts = service.subscribe(PromptSubject::new(&prefix, &session)).await?;
    service.flush().await?;
    enroll.arg("enroll");
    let reviewer = peer_command(enroll, None).await?;
    let owner = host.clone();
    let scheduler = tokio::spawn(async move { owner.run().await });
    let task = "Review the payment retry after a timeout";
    let mut send = command("quinn")?;
    send.args(["send", "--to", &reviewer, "--request-id", "security"]);
    let id = peer_command(send, Some(task)).await?;
    let mut review = command("remy")?;
    review.args([
        "run",
        "--acp-prefix",
        ACP_PREFIX,
        "--max-turns",
        "1",
        "--review-project",
        "shop",
        "--review-team",
        "checkout",
        "--review-on-demand",
    ]);
    let worker = tokio::spawn(peer_command(review, None));
    let frame = timeout(Duration::from_secs(15), prompts.next())
        .await?
        .ok_or_else(|| anyhow!("missing ACP prompt"))?;
    let headers = frame.headers.unwrap_or_default();
    let prompt: PromptRequest = decode_request_params("session/prompt", &headers, &frame.payload)?;
    ensure!(prompt.session_id.to_string() == SESSION, "unexpected Session");
    let nonce = review_nonce(&prompt)?.to_owned();
    let Some(ContentBlock::Text(text)) = prompt.prompt.first() else {
        return Err(anyhow!("missing text"));
    };
    ensure!(text.text.contains(task), "unexpected assignment");
    let elicitation = review_request(&nonce);
    let proxy = NatsClientProxy::new(agent.clone(), session.clone(), prefix.clone(), Duration::from_secs(30));
    ensure!(
        proxy
            .elicitation_create(review_request("stale"))
            .await
            .is_err_and(|e| e.code == agent_client_protocol::ErrorCode::METHOD_NOT_FOUND),
        "stale nonce accepted"
    );
    let waiting = tokio::spawn({
        let proxy = NatsClientProxy::new(agent.clone(), session.clone(), prefix.clone(), Duration::from_secs(30));
        let elicitation = elicitation.clone();
        async move {
            proxy
                .elicitation_create(elicitation)
                .await
                .map_err(|error| anyhow!("elicitation failed: {error}"))
        }
    });
    let pending = pending_input(&app, &operator, &id).await?;
    let answer_bytes = invoke(&app, &operator, ANSWER, &answer(&pending, "security"), StatusCode::OK).await?;
    let answered = AnswerSessionInputResponse::decode_from_slice(&answer_bytes)?;
    assert_eq!(answered.input.choice.as_deref(), Some("security"));
    invoke(
        &app,
        &operator,
        ANSWER,
        &answer(&pending, "performance"),
        StatusCode::CONFLICT,
    )
    .await?;
    let response = waiting.await??;
    let focus = accepted_focus(&response.action)?;
    assert_eq!(focus, "security");
    ensure!(
        proxy
            .elicitation_create(elicitation)
            .await
            .is_err_and(|e| e.code == agent_client_protocol::ErrorCode::METHOD_NOT_FOUND),
        "review nonce replay must be refused"
    );
    let input = format!("The reviewer selected {focus}.\n{}", text.text);
    let reply = agent::answer_turn(&agent, &prefix, &session, &headers, &input).await?;
    ensure!(!reply.is_empty(), "missing response");
    ensure!(worker.await??.is_empty(), "worker exposed private output");
    service.flush().await?;
    assert!(timeout(Duration::from_millis(150), prompts.next()).await.is_err());
    let activity = operator.activity(&setup, &host).await?;
    assert!(
        activity
            .entries
            .iter()
            .any(|e| e.handoff_id.as_deref() == Some(&id) && e.status.as_deref() == Some("acknowledged"))
    );
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|e| e.reply_to.as_deref() == Some(&id))
            .count(),
        1
    );
    scheduler.abort();
    input_server.stop().await.map_err(|_| anyhow!("stop input"))?;
    server.stop().await.map_err(|_| anyhow!("stop peer"))?;
    Ok(())
}
