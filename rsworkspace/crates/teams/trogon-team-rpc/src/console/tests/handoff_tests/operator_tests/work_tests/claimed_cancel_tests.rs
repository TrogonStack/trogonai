use super::super::super::receive;
use super::*;
use anyhow::ensure;
use std::time::Duration;
use trogon_peer_nats::PeerRpcClientError;
use trogon_team_rpc::run_claimed;
use trogonai_proto::peers::v1alpha1 as peer;

use super::claimed_fixture::{PRIVATE, Review, claim};
const CANCELLED_REPLY: &str = "should never become a managed reply";

#[tokio::test]
async fn signed_operator_cancels_claimed_work_during_an_in_flight_prompt() -> Result<()> {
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

    let cancel = CancelWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: held.task.task_id.clone(),
        expected_revision: Some(held.revision.get()),
        fencing_token: Some(held.fencing_token.get()),
    };
    let mut invocations = 0;
    let worker = run_claimed(
        &remy,
        &reviewer.attachment.attachment_ref,
        &remy_work,
        &held,
        async |id, frame| {
            ensure!(id == request_id, "unexpected private assignment");
            ensure!(frame.contains(PRIVATE), "prompt lost the private request");
            invocations += 1;
            let activity = operator.activity(&setup, &host).await?;
            assert!(activity.agents.iter().any(|agent| {
                agent.agent_id.as_deref() == Some("remy")
                    && agent.availability.as_deref() == Some("busy")
                    && agent.delivery_capability.as_deref() == Some("private_role_worker")
            }));
            let body = send(&app, &operator, WORK, "CancelWork", &cancel, StatusCode::OK).await?;
            let stopped = CancelWorkResponse::decode_from_slice(&body)?;
            ensure!(
                stopped.work.status.as_deref() == Some("cancelled"),
                "signed cancel did not stop claimed work"
            );
            Ok(CANCELLED_REPLY.to_owned())
        },
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(10), worker).await?.is_err(),
        "cancelled claim completed a managed turn"
    );
    assert_eq!(invocations, 1);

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

    let prepared = receive(&remy, &reviewer).await?;
    assert_eq!(prepared.batch.message_ids, [request_id.as_str()]);
    assert_eq!(prepared.messages[0].text.as_deref(), Some(PRIVATE));
    assert_eq!(
        prepared.messages[0].metadata.message_id.as_deref(),
        Some(request_id.as_str())
    );

    let activity = operator.activity(&setup, &host).await?;
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(request_id.as_str()) && entry.status.as_deref() == Some("prepared")
    }));
    assert!(
        activity
            .entries
            .iter()
            .all(|entry| entry.reply_to.as_deref() != Some(request_id.as_str()))
    );

    let retry = run_claimed(
        &remy,
        &reviewer.attachment.attachment_ref,
        &remy_work,
        &held,
        async |_, _| {
            invocations += 1;
            anyhow::bail!("cancelled claim must not start another turn")
        },
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(10), retry).await?.is_err(),
        "retry after cancel succeeded"
    );
    assert_eq!(invocations, 1);

    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let empty = quinn
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await?;
    assert!(!empty.batch.is_set());
    assert!(empty.messages.is_empty());

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
