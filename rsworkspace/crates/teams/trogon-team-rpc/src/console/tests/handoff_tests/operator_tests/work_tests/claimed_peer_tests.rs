use super::super::super::{agent, receive};
use super::*;
use anyhow::ensure;
use std::time::Duration;
use tokio::time::timeout;
use trogonai_proto::peers::v1alpha1 as peer;

use super::claimed_fixture::{PRIVATE, Review, claim};

fn claimed_args(fencing_token: u64) -> Vec<String> {
    vec![
        "run-claimed".into(),
        "--acp-prefix".into(),
        "checkout_reviewer".into(),
        "--project".into(),
        setup::project().value,
        "--team".into(),
        "checkout".into(),
        "--task".into(),
        "task-1".into(),
        "--revision".into(),
        "2".into(),
        "--fencing-token".into(),
        fencing_token.to_string(),
    ]
}

async fn silent(command: tokio::process::Command) -> Result<()> {
    let output = run_command(command, None).await?;
    ensure!(output.status.success(), "peer command failed: {}", output.status);
    ensure!(
        String::from_utf8(output.stdout)?.trim_end().is_empty(),
        "run-claimed emitted private output"
    );
    Ok(())
}

#[tokio::test]
async fn packaged_run_claimed_replies_with_private_evidence_and_replays_silently() -> Result<()> {
    let broker = Broker::start().await?;
    let Some(_) = broker.peer_process("remy")? else {
        // Cargo unit tests do not receive the packaged binary. Bazel supplies it.
        return Ok(());
    };
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    setup.grant("remy").await?;

    let Review {
        request_id,
        held,
        remy_work: _,
    } = claim(&broker, &host, &operator, &app, &quinn, &lead, &reviewer).await?;

    remy.detach(&peer::DetachRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
    })
    .await?;

    let command = |fencing_token| -> Result<tokio::process::Command> {
        let mut process = broker
            .peer_process("remy")?
            .ok_or_else(|| anyhow::anyhow!("missing packaged team-peer"))?;
        process.args(claimed_args(fencing_token));
        Ok(process)
    };
    ensure!(
        !run_command(command(99)?, None).await?.status.success(),
        "wrong fence completed claimed work"
    );

    let reviewed = agent::responder(
        broker.service().await?,
        "checkout_reviewer",
        "session-remy",
        PRIVATE.into(),
    )
    .await?;
    let worker = silent(command(1)?);
    let reply = timeout(Duration::from_secs(110), async {
        let (text, ()) = tokio::try_join!(async { reviewed.await? }, worker)?;
        Ok::<_, anyhow::Error>(text)
    })
    .await??;
    ensure!(!reply.trim().is_empty(), "missing managed reply text");

    let body = send(&app, &operator, WORK, "GetWork", &held.task, StatusCode::OK).await?;
    let read = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(read.work.status.as_deref(), Some("completed"));
    assert_eq!(read.work.holder_id.as_deref(), Some("remy"));
    assert_eq!(read.work.fencing_token, Some(1));
    assert_eq!(read.work.result_correlation_id.as_deref(), Some(request_id.as_str()));
    let reply_id = read
        .work
        .result_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing result id"))?;
    assert_eq!(read.work.result_evidence_ref.as_deref(), Some(reply_id));
    assert_ne!(reply_id, request_id);

    // Replaying a completed claim must leave the next request under operator control.
    // The reviewer can spend longer than Quinn's idle lease in the model turn.
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let next = quinn.send(&assignment(&lead, &reviewer, "next-review")).await?;
    host.reconcile(1).await?;
    let next_status = async || -> Result<String> {
        setup
            .activity(&host)
            .await?
            .entries
            .into_iter()
            .find(|entry| entry.handoff_id == next.message.message_id)
            .and_then(|entry| entry.status)
            .ok_or_else(|| anyhow::anyhow!("missing next assignment"))
    };
    assert_eq!(next_status().await?, "queued");
    silent(command(1)?).await?;
    assert_eq!(next_status().await?, "queued");
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let replies = receive(&quinn, &lead).await?;
    assert_eq!(replies.messages.len(), 1);
    assert_eq!(
        replies.messages[0].metadata.reply_to_message_id.as_deref(),
        Some(request_id.as_str())
    );
    assert_eq!(replies.messages[0].metadata.message_id.as_deref(), Some(reply_id));
    assert_eq!(replies.messages[0].text.as_deref(), Some(reply.as_str()));
    assert_eq!(receive(&quinn, &lead).await?, replies);

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
