use std::time::Duration;

use anyhow::{Result, ensure};
use async_nats::jetstream;

use super::super::{Broker, Setup, assignment, enrollment, receive};

#[tokio::test]
async fn host_restart_after_intake_settles_one_inbox_and_presentation() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let accepted = quinn.send(&assignment(&lead, &reviewer, "intake-restart-1")).await?;
    let handoff_id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("handoff"))?;

    // Explicit service reconciliation intakes once without settling the sender.
    host.reconcile(0).await?;
    let lead_id = trogon_peer::PeerId::parse(lead.peer_id.as_deref().ok_or_else(|| anyhow::anyhow!("lead"))?)?;
    let reviewer_id =
        trogon_peer::PeerId::parse(reviewer.peer_id.as_deref().ok_or_else(|| anyhow::anyhow!("reviewer"))?)?;
    let store = setup.peer_store().await?;
    let sender = store.history(&lead_id).await?;
    let recipient = store.history(&reviewer_id).await?;
    drop(store);
    assert_eq!(recipient.state().inbox.len(), 1);
    assert_eq!(
        recipient.state().inbox[0].message.message_id.as_deref(),
        Some(handoff_id)
    );
    assert!(recipient.state().batches.is_empty());
    assert_eq!(sender.state().outbox.len(), 1);
    assert!(!sender.state().outbox[0].settlement.is_set());

    drop(remy);
    drop(quinn);
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    drop(host);
    service.drain().await?;

    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&replacement).await?;
    setup.js.query_account().await?;
    let owner = host.clone();
    let scheduler = tokio::spawn(async move { owner.run().await });
    let remy = broker.rpc("remy").await?;
    let current = remy.enroll(&enrollment("remy", "one")).await?;
    assert_eq!(reviewer.peer_id, current.peer_id);

    let prepared = receive(&remy, &current).await?;
    assert_eq!(prepared.batch.message_ids, [handoff_id]);
    assert_eq!(prepared.messages.len(), 1);
    assert_eq!(prepared.messages[0].metadata, accepted.message);
    assert_eq!(
        prepared.messages[0].text.as_deref(),
        Some("Review the payment retry after a timeout")
    );

    let store = setup.peer_store().await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut ticks = tokio::time::interval(Duration::from_millis(100));
        loop {
            ticks.tick().await;
            let sender = store.history(&lead_id).await?;
            let recipient = store.history(&reviewer_id).await?;
            ensure!(recipient.state().inbox.len() == 1, "duplicate recipient intake");
            ensure!(recipient.state().batches.len() == 1, "duplicate presentation");
            if sender.state().outbox[0].settlement.is_set() {
                return Ok::<_, anyhow::Error>(());
            }
        }
    })
    .await??;

    assert_eq!(receive(&remy, &current).await?, prepared);
    let activity = setup.activity(&host).await?;
    assert_eq!(activity.entries.len(), 1);
    assert_eq!(activity.entries[0].handoff_id.as_deref(), Some(handoff_id));
    assert_eq!(activity.entries[0].status.as_deref(), Some("prepared"));

    scheduler.abort();
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
