mod elicitation_tests;

use super::super::super::agent;
use super::super::packaged_tests::invoke as peer_command;
use super::*;
use acp_nats::{
    AcpPrefix, AcpSessionId, jetstream::provision::provision_streams, nats::commands::PromptSubject,
    wire::decode_request_params,
};
use agent_client_protocol::v1::schema::{ContentBlock, PromptRequest};
use anyhow::{anyhow, ensure};
use futures::StreamExt;
use trogon_nats::jetstream::NatsJetStreamClient;

async fn pending_input(app: &Router, operator: &Operator, id: &str) -> Result<SessionInput> {
    timeout(Duration::from_secs(15), async {
        loop {
            let response = app
                .clone()
                .oneshot(operator.post(GET, get(id).encode_to_vec())?)
                .await?;
            match response.status() {
                StatusCode::OK => {
                    let body = to_bytes(response.into_body(), 65536).await?;
                    let value = GetSessionInputResponse::decode_from_slice(&body)?;
                    ensure!(
                        value.input.state.as_deref() == Some("pending"),
                        "expected pending request"
                    );
                    return Ok((*value.input).clone());
                }
                StatusCode::NOT_FOUND | StatusCode::FORBIDDEN => tokio::time::sleep(Duration::from_millis(100)).await,
                status => return Err(anyhow!("unexpected review lookup status {status}")),
            }
        }
    })
    .await?
}

#[tokio::test]
async fn packaged_review_choice_reaches_only_the_selected_turn() -> Result<()> {
    let Some(broker) = Broker::packaged_review_grants().await? else {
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
    let prefix = AcpPrefix::new("checkout_reviewer")?;
    let session = AcpSessionId::new("session-remy")?;
    provision_streams(&NatsJetStreamClient::new(setup.js.clone()), &prefix).await?;
    let mut prompts = service.subscribe(PromptSubject::new(&prefix, &session)).await?;
    service.flush().await?;
    enroll.arg("enroll");
    let reviewer = peer_command(enroll, None).await?;
    let owner = host.clone();
    let scheduler = tokio::spawn(async move { owner.run().await });
    let task = "Review the payment retry after a timeout";
    for decision in ["decline", "security"] {
        let mut send = command("quinn")?;
        send.args(["send", "--to", &reviewer, "--request-id", decision]);
        let id = peer_command(send, Some(task)).await?;
        let mut review = command("remy")?;
        review.args([
            "run",
            "--acp-prefix",
            "checkout_reviewer",
            "--max-turns",
            "1",
            "--review-project",
            "shop",
            "--review-team",
            "checkout",
        ]);
        let worker = tokio::spawn(peer_command(review, None));
        let pending = pending_input(&app, &operator, &id).await?;
        let responder = if decision == "security" {
            Some(
                agent::responder(
                    broker.service().await?,
                    "checkout_reviewer",
                    "session-remy",
                    task.into(),
                )
                .await?,
            )
        } else {
            None
        };
        let answer_bytes = invoke(&app, &operator, ANSWER, &answer(&pending, decision), StatusCode::OK).await?;
        let result = AnswerSessionInputResponse::decode_from_slice(&answer_bytes)?;
        if let Some(responder) = responder {
            assert_eq!(result.input.choice.as_deref(), Some("security"));
            let frame = timeout(Duration::from_secs(10), prompts.next())
                .await?
                .ok_or_else(|| anyhow!("missing ACP prompt"))?;
            let prompt: PromptRequest =
                decode_request_params("session/prompt", &frame.headers.unwrap_or_default(), &frame.payload)?;
            let Some(ContentBlock::Text(text)) = prompt.prompt.first() else {
                return Err(anyhow!("missing text"));
            };
            ensure!(
                text.text
                    .lines()
                    .nth(1)
                    .is_some_and(|line| line.starts_with("Trusted review focus: prioritize security.")),
                "missing signed focus"
            );
            ensure!(!responder.await??.is_empty(), "empty review");
        } else {
            assert_eq!(result.input.state.as_deref(), Some("declined"));
        }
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
    }
    scheduler.abort();
    input_server.stop().await.map_err(|_| anyhow!("stop input"))?;
    server.stop().await.map_err(|_| anyhow!("stop peer"))?;
    Ok(())
}
