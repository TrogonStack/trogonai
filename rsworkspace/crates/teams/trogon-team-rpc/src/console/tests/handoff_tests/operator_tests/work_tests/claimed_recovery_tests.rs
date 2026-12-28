use super::super::super::receive;
use super::*;
use anyhow::ensure;
use async_nats::jetstream;
use std::time::Duration;
use trogon_team_rpc::run_claimed;

use super::claimed_fixture::{PRIVATE, Review, claim};
const REPLY: &str = "Verified with committed evidence";

#[tokio::test]
async fn run_claimed_reuses_committed_reply_after_host_replacement() -> Result<()> {
    recover_after(CrashPoint::Reply).await
}

#[tokio::test]
async fn run_claimed_recovers_only_the_pending_ack_after_completion() -> Result<()> {
    recover_after(CrashPoint::Completion).await
}

enum CrashPoint {
    Reply,
    Completion,
}

async fn recover_after(point: CrashPoint) -> Result<()> {
    let broker = Broker::start().await?;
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
        remy_work,
    } = claim(&broker, &host, &operator, &app, &quinn, &lead, &reviewer).await?;

    let prepared = receive(&remy, &reviewer).await?;
    assert_eq!(prepared.batch.message_ids, [request_id.as_str()]);
    assert_eq!(prepared.messages[0].text.as_deref(), Some(PRIVATE));
    let mut reply = assignment(&reviewer, &lead, &format!("managed-reply-{request_id}"));
    reply.reply_to_message_id = Some(request_id.clone());
    reply.text = Some(REPLY.into());
    let answered = remy.send(&reply).await?;
    assert_eq!(remy.send(&reply).await?, answered);
    let reply_id = answered
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing managed reply id"))?
        .to_owned();
    assert_ne!(reply_id, request_id);

    if matches!(point, CrashPoint::Completion) {
        let completed = remy_work
            .complete_work(&CompleteWorkRequest {
                project_id: held.task.project_id.clone(),
                team_id: held.task.team_id.clone(),
                task_id: held.task.task_id.clone(),
                expected_revision: Some(held.revision.get()),
                fencing_token: Some(held.fencing_token.get()),
                result_id: Some(reply_id.clone()),
                correlation_id: Some(request_id.clone()),
                evidence_ref: Some(reply_id.clone()),
            })
            .await?;
        assert_eq!(completed.work.status.as_deref(), Some("completed"));
    }

    // Lose the worker and host before acknowledging the private request.
    drop(remy_work);
    drop(remy);
    drop(quinn);
    drop(app);
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    drop(host);
    service.drain().await?;

    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&replacement).await?;
    let work = host.register_work(&replacement).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;

    let remy = broker.rpc("remy").await?;
    let current = remy.enroll(&enrollment("remy", "one")).await?;
    let remy_work = broker.work("remy").await?;
    assert_eq!(receive(&remy, &current).await?, prepared);

    let mut invocations = 0;
    let worker = run_claimed(
        &remy,
        &current.attachment.attachment_ref,
        &remy_work,
        &held,
        async |id, _| {
            ensure!(id == request_id, "unexpected recovered assignment");
            invocations += 1;
            anyhow::bail!("committed reply must not start a new turn")
        },
    );
    tokio::time::timeout(Duration::from_secs(10), worker).await??;
    assert_eq!(invocations, 0);

    let body = send(&app, &operator, WORK, "GetWork", &held.task, StatusCode::OK).await?;
    let read = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(read.work.status.as_deref(), Some("completed"));
    assert_eq!(read.work.holder_id.as_deref(), Some("remy"));
    assert_eq!(read.work.fencing_token, Some(held.fencing_token.get()));
    assert_eq!(read.work.result_correlation_id.as_deref(), Some(request_id.as_str()));
    assert_eq!(read.work.result_id.as_deref(), Some(reply_id.as_str()));
    assert_eq!(read.work.result_evidence_ref.as_deref(), Some(reply_id.as_str()));
    assert!(remy_work.list_eligible_work(&list()).await?.offers.is_empty());

    host.reconcile(1).await?;
    let quinn = broker.rpc("quinn").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let replies = receive(&quinn, &lead).await?;
    assert_eq!(replies.messages.len(), 1);
    assert_eq!(
        replies.messages[0].metadata.reply_to_message_id.as_deref(),
        Some(request_id.as_str())
    );
    assert_eq!(
        replies.messages[0].metadata.message_id.as_deref(),
        Some(reply_id.as_str())
    );
    assert_eq!(replies.messages[0].text.as_deref(), Some(REPLY));
    assert_eq!(receive(&quinn, &lead).await?, replies);

    let activity = operator.activity(&setup, &host).await?;
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(request_id.as_str()) && entry.status.as_deref() == Some("acknowledged")
    }));
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| entry.reply_to.as_deref() == Some(request_id.as_str()))
            .count(),
        1
    );

    let next = quinn.send(&assignment(&lead, &current, "next-assignment")).await?;
    host.reconcile(2).await?;
    let replay = run_claimed(
        &remy,
        &current.attachment.attachment_ref,
        &remy_work,
        &held,
        async |_, _| anyhow::bail!("a completed claim cannot consume the next assignment"),
    );
    tokio::time::timeout(Duration::from_secs(10), replay).await??;
    let activity = operator.activity(&setup, &host).await?;
    assert!(
        activity
            .entries
            .iter()
            .any(|entry| { entry.handoff_id == next.message.message_id && entry.status.as_deref() == Some("queued") })
    );

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
