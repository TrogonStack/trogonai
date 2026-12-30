//! Authenticated managed Peer roster pages over real TLS JetStream.
use super::{Broker, Setup, assignment, denied, enrollment};
use anyhow::{Result, anyhow};
use async_nats::jetstream;
use trogon_peer_nats::PeerRpcClient;
use trogonai_proto::peers::v1alpha1 as peer;

fn page(attachment: &peer::EnrollResponse, page_token: Option<String>) -> peer::RosterRequest {
    peer::RosterRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        page_size: Some(1),
        page_token,
    }
}

async fn expect_pages(client: &PeerRpcClient, attachment: &peer::EnrollResponse, expected: &[&str]) -> Result<()> {
    let mut cursor = None;
    for &id in expected {
        let response = client.roster(&page(attachment, cursor)).await?;
        assert_eq!(response.peers.len(), 1);
        assert_eq!(response.peers[0].peer_id.as_deref(), Some(id));
        assert_eq!(response.next_page_token.as_deref(), Some(id));
        cursor = response.next_page_token;
    }
    let end = client.roster(&page(attachment, cursor)).await?;
    assert!(end.peers.is_empty() && end.next_page_token.is_none());
    Ok(())
}

#[tokio::test]
async fn paged_managed_roster_drops_removed_peer_after_host_reload() -> Result<()> {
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
    let lead_id = lead.peer_id.as_deref().ok_or_else(|| anyhow!("lead peer id"))?;
    let removed_id = reviewer.peer_id.as_deref().ok_or_else(|| anyhow!("reviewer peer id"))?;
    assert_ne!(lead_id, removed_id);
    let mut expected = [lead_id, removed_id];
    expected.sort_unstable();
    expect_pages(&quinn, &lead, &expected).await?;
    let request = assignment(&lead, &reviewer, "before-remove");
    let accepted = quinn.send(&request).await?;
    let status = peer::StatusRequest {
        attachment_ref: lead.attachment.attachment_ref.clone(),
        idempotency_key: request.idempotency_key.clone(),
    };
    assert_eq!(quinn.status(&status).await?.message, accepted.message);

    setup.remove_remy().await?;
    server.stop().await.map_err(|_| anyhow!("stop peers"))?;
    drop(host);
    service.drain().await?;

    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&replacement).await?;
    setup.js.query_account().await?;
    // Use the original attachments and a previously valid cursor.
    expect_pages(&quinn, &lead, &[lead_id]).await?;
    let rest = quinn.roster(&page(&lead, Some(expected[0].to_owned()))).await?;
    assert!(rest.peers.iter().all(|row| row.peer_id == lead.peer_id));
    assert_ne!(rest.next_page_token.as_deref(), Some(removed_id));
    assert!(quinn.status(&status).await.is_err_and(denied));
    assert!(remy.roster(&page(&reviewer, None)).await.is_err_and(denied));

    assert!(
        quinn
            .send(&assignment(&lead, &reviewer, "after-remove"))
            .await
            .is_err_and(denied),
        "send to removed peer remained allowed"
    );
    assert!(
        remy.send(&assignment(&reviewer, &lead, "from-removed"))
            .await
            .is_err_and(denied),
        "removed peer could still send"
    );

    server.stop().await.map_err(|_| anyhow!("stop replacement"))?;
    Ok(())
}
