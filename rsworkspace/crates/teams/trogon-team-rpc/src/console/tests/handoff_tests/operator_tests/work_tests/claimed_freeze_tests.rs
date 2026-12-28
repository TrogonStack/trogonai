use super::super::super::receive;
use super::handoff_limits_tests::{assert_handoffs, ceilings, expires_at_ms, reserve};
use super::*;
use buffa::Message;
use futures::StreamExt;
use std::{
    pin::pin,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use trogon_peer_nats::PeerRpcClientError;
use trogon_team_rpc::run_claimed;
use trogonai_proto::peers::v1alpha1 as peer;

use super::claimed_fixture::{PRIVATE, Review, claim};

#[tokio::test]
async fn signed_operator_cancels_claimed_work_while_active_handoffs_are_frozen() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let limits = setup.provision_work_limits().await?;
    let deadline = expires_at_ms(600_000)?;
    let frozen = limits
        .publish_with_handoff_limit("checkout", ceilings(), 10, 0, deadline, 0)
        .await?;
    let host = setup.handoff_host().await?;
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
    assert_eq!(
        prepared.messages[0].metadata.message_id.as_deref(),
        Some(request_id.as_str())
    );
    assert_handoffs(&app, &operator, "remy", 0, 0).await?;
    let cancel = CancelWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: held.task.task_id.clone(),
        expected_revision: Some(held.revision.get()),
        fencing_token: Some(held.fencing_token.get()),
    };
    let invocations = AtomicUsize::new(0);
    let mut prepares = service.subscribe("peer.v1.remy.PeerService.PrepareBatch").await?;
    service.flush().await?;
    let mut worker = pin!(run_claimed(
        &remy,
        &reviewer.attachment.attachment_ref,
        &remy_work,
        &held,
        async |_, _| {
            invocations.fetch_add(1, Ordering::Relaxed);
            anyhow::bail!("frozen active handoff must not start a turn")
        },
    ));

    // A second request proves the worker handled the first refusal and
    // stayed attached, without relying on a timer to race the retry.
    let observe_retry = async {
        let mut attempts = 0;
        while attempts < 2 {
            let message = prepares
                .next()
                .await
                .ok_or_else(|| anyhow::anyhow!("prepare subscription closed"))?;
            let request = peer::PrepareBatchRequest::decode_from_slice(&message.payload)?;
            if request.reserve_turn_for.as_deref() == Some(request_id.as_str()) {
                attempts += 1;
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        result = &mut worker => anyhow::bail!("worker stopped before cancellation: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(10), observe_retry) => result??,
    }
    assert_handoffs(&app, &operator, "remy", 0, 0).await?;
    let body = send(&app, &operator, WORK, "CancelWork", &cancel, StatusCode::OK).await?;
    let stopped = CancelWorkResponse::decode_from_slice(&body)?;
    assert_eq!(stopped.work.status.as_deref(), Some("cancelled"));

    let Err(error) = tokio::time::timeout(Duration::from_secs(10), worker).await? else {
        anyhow::bail!("cancelled freeze wait completed a managed turn");
    };
    // Cancelled Work hides its private correlation from the former holder.
    assert_eq!(error.to_string(), "missing correlation");
    let cancelled = remy_work.get_work(&held.task).await?;
    assert_eq!(cancelled.work.status.as_deref(), Some("cancelled"));
    assert!(cancelled.work.correlation_id.is_none());
    assert_eq!(invocations.load(Ordering::Relaxed), 0);

    let body = send(&app, &operator, WORK, "GetWork", &held.task, StatusCode::OK).await?;
    let read = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(read.work.status.as_deref(), Some("cancelled"));
    assert_eq!(read.work.holder_id.as_deref(), Some("remy"));
    assert_eq!(read.work.fencing_token, Some(held.fencing_token.get()));
    assert!(read.work.result_id.is_none());
    assert!(read.work.result_evidence_ref.is_none());
    assert!(read.work.result_correlation_id.is_none());
    assert!(remy_work.list_eligible_work(&list()).await?.offers.is_empty());

    let reply_key = peer::StatusRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
        idempotency_key: Some(format!("managed-reply-{request_id}")),
    };
    assert!(matches!(
        remy.status(&reply_key).await,
        Err(PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault)))
            if fault.code().code() == trogonai_proto::google::rpc::Code::NOT_FOUND
    ));

    let still = receive(&remy, &reviewer).await?;
    assert_eq!(still.batch.batch_id, prepared.batch.batch_id);
    assert_eq!(still.batch.message_ids, [request_id.as_str()]);
    assert_eq!(still.messages[0].text.as_deref(), Some(PRIVATE));

    let activity = operator.activity(&setup, &host).await?;
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(request_id.as_str())
            && entry.status.as_deref() == Some("prepared")
            && entry.reserved_turns == Some(0)
    }));
    assert!(
        activity
            .entries
            .iter()
            .all(|entry| entry.reply_to.as_deref() != Some(request_id.as_str()))
    );
    assert_handoffs(&app, &operator, "remy", 0, 0).await?;

    // Opening capacity after cancel must still see the first attempt unused.
    limits
        .publish_with_handoff_limit("checkout", ceilings(), 10, 1, deadline, frozen)
        .await?;
    assert_eq!(
        remy.prepare_batch(&reserve(&reviewer, &request_id))
            .await?
            .reserved_turn_attempt,
        Some(1)
    );
    assert_handoffs(&app, &operator, "remy", 1, 1).await?;

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
