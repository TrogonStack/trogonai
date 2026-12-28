use super::super::{Broker, Setup, assignment, denied, enrollment};
use anyhow::{Result, ensure};
use async_nats::jetstream;
use std::{num::NonZeroU32, time::Duration};
use trogon_peer_context::PeerContext;
use trogon_team_rpc::run_attached;
use trogonai_proto::peers::v1alpha1 as peer;

/// Quinn's private assignment must never appear on Sage's synthetic review request.
const SYNTHETIC: &str = "Confirm retry idempotency without private payer details";

#[tokio::test]
async fn nested_reviewer_handoff_keeps_private_text_off_sage_and_consumes_each_reply() -> Result<()> {
    let private = super::super::agent::assignment_text().await?;
    ensure!(
        !SYNTHETIC.contains(private.as_str()) && !private.contains(SYNTHETIC),
        "fixture texts must stay distinct"
    );

    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_sage(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let sage = broker.rpc("sage").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let helper = sage.enroll(&enrollment("sage", "one")).await?;

    let mut send = assignment(&lead, &reviewer, "nested-1");
    send.text = Some(private.clone());
    let request = quinn.send(&send).await?;
    let request_id = request
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing Quinn request id"))?;
    host.reconcile(0).await?;

    let sage_batch = sage
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: helper.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await?;
    assert!(!sage_batch.batch.is_set());
    assert!(sage_batch.messages.is_empty());
    assert!(
        sage.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await
        .is_err_and(denied)
    );

    // The participant asks for a second opinion using only an independently
    // authored question. Acknowledging the original delivery frees its inbox
    // for Sage's reply without answering Quinn early.
    let initial = super::receive(&remy, &reviewer).await?;
    let frame = PeerContext::render(&initial.batch, &initial.messages)?;
    let (mut first_turn, first_done) =
        super::super::agent::reviewer(broker.reviewer().await?, broker.service().await?, private.clone()).await?;
    assert_eq!(
        first_turn.prompt(&request_id, frame.as_str()).await?,
        first_done.await??
    );
    drop(first_turn);
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let mut escalate = assignment(&reviewer, &helper, "sage-nested-1");
    escalate.text = Some(SYNTHETIC.into());
    let accepted = remy.send(&escalate).await?;
    let nested_id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing nested id"))?;
    remy.acknowledge_batch(&peer::AcknowledgeBatchRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
        batch_id: initial.batch.batch_id.clone(),
    })
    .await?;
    host.reconcile(1).await?;
    drop(remy);

    let helper = sage.enroll(&enrollment("sage", "one")).await?;
    let (mut sage_turn, sage_done) =
        super::super::agent::sage(broker.sage().await?, broker.service().await?, SYNTHETIC.into()).await?;
    let sage_worker = run_attached(
        &sage,
        &helper.attachment.attachment_ref,
        NonZeroU32::MIN,
        async |id, frame| {
            ensure!(id == nested_id && !frame.contains(private.as_str()), "wrong Sage input");
            sage_turn.prompt(id, frame).await
        },
    );
    tokio::time::timeout(Duration::from_secs(115), sage_worker).await??;
    let sage_reply = sage_done.await??;
    host.reconcile(2).await?;
    assert_eq!(setup.activity(&host).await?.entries.len(), 3);

    // Only the durable reply delivered to the replacement client may start
    // Remy's second ACP turn. The expected text is checked by the recipient.
    let remy = broker.rpc("remy").await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let (mut review, reviewed) =
        super::super::agent::reviewer(broker.reviewer().await?, broker.service().await?, sage_reply).await?;
    let consume = run_attached(
        &remy,
        &reviewer.attachment.attachment_ref,
        NonZeroU32::MIN,
        async |id, frame| {
            let answer = review.prompt(id, frame).await?;
            let mut reply = assignment(&reviewer, &lead, &format!("managed-reply-{request_id}"));
            reply.reply_to_message_id = Some(request_id.clone());
            reply.text = Some(answer.clone());
            let sent = remy.send(&reply).await?;
            ensure!(
                sent.message.reply_to_message_id == reply.reply_to_message_id,
                "wrong parent"
            );
            Ok(answer)
        },
    );
    tokio::time::timeout(Duration::from_secs(115), consume).await??;
    let remy_reply = reviewed.await??;
    host.reconcile(3).await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let (mut receive, received) =
        super::super::agent::lead(broker.lead().await?, broker.service().await?, remy_reply).await?;
    let quinn_worker = run_attached(
        &quinn,
        &lead.attachment.attachment_ref,
        NonZeroU32::MIN,
        async |id, frame| receive.prompt(id, frame).await,
    );
    tokio::time::timeout(Duration::from_secs(115), quinn_worker).await??;
    received.await??;

    host.reconcile(4).await?;
    let activity = setup.activity(&host).await?;
    assert_eq!(activity.entries.len(), 4);
    assert!(
        activity
            .entries
            .iter()
            .all(|entry| entry.status.as_deref() == Some("acknowledged"))
    );
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| entry.reply_to.as_deref() == Some(request_id.as_str()))
            .count(),
        1
    );
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| entry.reply_to.as_deref() == Some(nested_id))
            .count(),
        1
    );
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(request_id.as_str())
            && entry.sender_agent_id.as_deref() == Some("quinn")
            && entry.recipient_agent_id.as_deref() == Some("remy")
    }));
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(nested_id)
            && entry.sender_agent_id.as_deref() == Some("remy")
            && entry.recipient_agent_id.as_deref() == Some("sage")
    }));
    assert!(
        activity
            .entries
            .iter()
            .filter(|entry| entry.reply_to.is_some())
            .all(|entry| {
                !activity
                    .entries
                    .iter()
                    .any(|other| other.reply_to.as_deref() == entry.handoff_id.as_deref())
            })
    );

    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
