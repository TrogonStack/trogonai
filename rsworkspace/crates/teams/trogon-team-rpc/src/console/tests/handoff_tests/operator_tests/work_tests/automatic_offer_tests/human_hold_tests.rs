use super::status_tests::{private_request, ready, standing_members};
use super::*;

#[tokio::test]
async fn human_hold_withdraws_private_readiness_and_refuses_a_stale_claim() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host_options(false, true).await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;
    let (quinn, remy, lead, reviewer) = standing_members(&broker, &setup).await?;
    let recipient = broker.work("remy").await?;
    let accepted = quinn.send(&private_request(&lead, "private-hold")).await?;
    let id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("handoff"))?;
    host.reconcile(0).await?;
    let task = crate::handoff::automatic_task_id(id);
    let matching = worker_list(3, true);
    let before = recipient.list_eligible_work(&matching).await?;
    assert_eq!(before.offers.len(), 1);
    assert_eq!(before.offers[0].task_id.as_deref(), Some(task.as_str()));
    let claim = claim_private(&task, 1, &reviewer.attachment.attachment_ref);
    for condition in [
        peer::PeerCondition::PEER_CONDITION_APPROVAL,
        peer::PeerCondition::PEER_CONDITION_INPUT,
    ] {
        remy.heartbeat(&peer::HeartbeatRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_BLOCKED.into()),
            condition: Some(condition.into()),
            ..Default::default()
        })
        .await?;
        assert!(recipient.list_eligible_work(&matching).await?.offers.is_empty());
        let unfiltered = recipient.list_eligible_work(&list()).await?;
        assert_eq!(unfiltered.offers.len(), 1);
        assert_eq!(unfiltered.offers[0].private_request_ready, None);
        assert!(recipient.claim_private_work(&claim).await.is_err_and(denied));
        assert_eq!(setup.task_actors(&task).await?.len(), 1);
        remy.heartbeat(&ready(&reviewer)).await?;
        assert_eq!(recipient.list_eligible_work(&matching).await?, before);
    }
    let held = recipient.claim_private_work(&claim).await?;
    assert_eq!(held.work.fencing_token, Some(1));
    assert_eq!(held.work.correlation_id.as_deref(), Some(id));
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
