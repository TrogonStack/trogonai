use super::super::{denied, receive};
use super::*;
use trogonai_proto::peers::v1alpha1 as peer;

const REMY_TASK: &str = "Remy: verify payment retry for cart A";
const SAGE_TASK: &str = "Sage: verify payment retry for cart B";
const REMY_REPLY: &str = "Remy done: cart A retry is idempotent";
const SAGE_REPLY: &str = "Sage done: cart B retry is idempotent";

#[tokio::test]
async fn supervised_quinn_assigns_two_workers_and_acks_correlated_replies() -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_sage(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    super::enable_supervisor(&operator, &setup, &host).await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let sage = broker.rpc("sage").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let helper = sage.enroll(&enrollment("sage", "one")).await?;

    let mut to_remy = assignment(&lead, &reviewer, "supervised-remy-1");
    to_remy.text = Some(REMY_TASK.into());
    let remy_accepted = quinn.send(&to_remy).await?;
    assert_eq!(quinn.send(&to_remy).await?, remy_accepted);
    let remy_id = remy_accepted
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing Remy assignment id"))?;

    let mut to_sage = assignment(&lead, &helper, "supervised-sage-1");
    to_sage.text = Some(SAGE_TASK.into());
    let sage_accepted = quinn.send(&to_sage).await?;
    assert_eq!(quinn.send(&to_sage).await?, sage_accepted);
    let sage_id = sage_accepted
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing Sage assignment id"))?;
    assert_ne!(remy_id, sage_id);

    assert!(
        remy.send(&assignment(&reviewer, &helper, "lateral-remy-sage"))
            .await
            .is_err_and(denied)
    );
    assert!(
        sage.send(&assignment(&helper, &reviewer, "lateral-sage-remy"))
            .await
            .is_err_and(denied)
    );

    host.reconcile(0).await?;
    let remy_batch = receive(&remy, &reviewer).await?;
    assert_eq!(remy_batch.batch.message_ids, [remy_id.as_str()]);
    assert_eq!(remy_batch.messages.len(), 1);
    assert_eq!(remy_batch.messages[0].metadata, remy_accepted.message);
    assert_eq!(remy_batch.messages[0].text.as_deref(), Some(REMY_TASK));
    assert!(
        remy.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: helper.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await
        .is_err_and(denied)
    );

    let sage_batch = receive(&sage, &helper).await?;
    assert_eq!(sage_batch.batch.message_ids, [sage_id.as_str()]);
    assert_eq!(sage_batch.messages.len(), 1);
    assert_eq!(sage_batch.messages[0].metadata, sage_accepted.message);
    assert_eq!(sage_batch.messages[0].text.as_deref(), Some(SAGE_TASK));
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

    let mut remy_reply = assignment(&reviewer, &lead, &format!("managed-reply-{remy_id}"));
    remy_reply.reply_to_message_id = Some(remy_id.clone());
    remy_reply.text = Some(REMY_REPLY.into());
    let remy_answered = remy.send(&remy_reply).await?;
    assert_eq!(remy.send(&remy_reply).await?, remy_answered);

    let mut sage_reply = assignment(&helper, &lead, &format!("managed-reply-{sage_id}"));
    sage_reply.reply_to_message_id = Some(sage_id.clone());
    sage_reply.text = Some(SAGE_REPLY.into());
    let sage_answered = sage.send(&sage_reply).await?;
    assert_eq!(sage.send(&sage_reply).await?, sage_answered);

    host.reconcile(1).await?;
    let first = receive(&quinn, &lead).await?;
    assert_eq!(first.messages.len(), 1);
    let first_meta = &first.messages[0].metadata;
    let (second_sender, second_reply_to, second_text) =
        if first_meta.reply_to_message_id.as_deref() == Some(remy_id.as_str()) {
            assert_eq!(first_meta.sender_peer_id, reviewer.peer_id);
            assert_eq!(first.messages[0].text.as_deref(), Some(REMY_REPLY));
            (helper.peer_id.clone(), sage_id.as_str(), SAGE_REPLY)
        } else {
            assert_eq!(first_meta.reply_to_message_id.as_deref(), Some(sage_id.as_str()));
            assert_eq!(first_meta.sender_peer_id, helper.peer_id);
            assert_eq!(first.messages[0].text.as_deref(), Some(SAGE_REPLY));
            (reviewer.peer_id.clone(), remy_id.as_str(), REMY_REPLY)
        };
    quinn
        .acknowledge_batch(&peer::AcknowledgeBatchRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
            batch_id: first.batch.batch_id.clone(),
        })
        .await?;

    let second = receive(&quinn, &lead).await?;
    assert_eq!(second.messages.len(), 1);
    assert_eq!(second.messages[0].metadata.sender_peer_id, second_sender);
    assert_eq!(
        second.messages[0].metadata.reply_to_message_id.as_deref(),
        Some(second_reply_to)
    );
    assert_eq!(second.messages[0].text.as_deref(), Some(second_text));
    quinn
        .acknowledge_batch(&peer::AcknowledgeBatchRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
            batch_id: second.batch.batch_id.clone(),
        })
        .await?;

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

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
