use super::super::denied;
use super::*;

#[tokio::test]
async fn newer_active_revision_keeps_session_pin_and_archive_denies_use() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;

    let pinned = operator.activity(&setup, &host).await?;
    assert_eq!(pinned.agents.len(), 2);
    let remy_presence = pinned
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_deref() == Some("remy"))
        .ok_or_else(|| anyhow::anyhow!("missing remy presence"))?;
    assert_eq!(remy_presence.agent_revision, Some(1));

    // A newer valid Active registry revision must not rewrite the Session pin.
    setup.activate_revision("remy", 2).await?;
    let still_pinned = operator.activity(&setup, &host).await?;
    let remy_presence = still_pinned
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_deref() == Some("remy"))
        .ok_or_else(|| anyhow::anyhow!("missing remy presence after activation"))?;
    assert_eq!(remy_presence.agent_revision, Some(1));
    assert!(
        !still_pinned
            .agents
            .iter()
            .any(|agent| agent.agent_id.as_deref() == Some("remy") && agent.agent_revision == Some(2))
    );

    let accepted = quinn.send(&assignment(&lead, &reviewer, "revision-pin-1")).await?;
    assert_eq!(
        quinn.send(&assignment(&lead, &reviewer, "revision-pin-1")).await?,
        accepted
    );
    host.reconcile(0).await?;
    let prepared = remy
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await?;
    assert_eq!(
        prepared.batch.message_ids,
        [accepted.message.message_id.as_deref().unwrap_or_default()]
    );

    setup.archive_agent("remy").await?;
    let after_archive = operator.activity(&setup, &host).await?;
    assert!(
        after_archive
            .agents
            .iter()
            .all(|agent| agent.agent_id.as_deref() != Some("remy"))
    );
    assert!(
        quinn
            .send(&assignment(&lead, &reviewer, "revision-pin-2"))
            .await
            .is_err_and(denied)
    );
    assert!(
        remy.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await
        .is_err_and(denied)
    );

    // Team removal stays a hard deny on the peer path too.
    setup.remove_remy().await?;
    assert!(
        quinn
            .send(&assignment(&lead, &reviewer, "revision-pin-3"))
            .await
            .is_err_and(denied)
    );
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
