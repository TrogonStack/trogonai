use super::status_tests::{private_request, standing_members};
use super::*;

#[tokio::test]
async fn review_suspends_private_offers_and_fences_a_previously_discovered_claim() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host_options(false, true).await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let (first, second) = Operator::pair().await?;
    let app = first.router(&setup, &host);
    first.activity(&setup, &host).await?;
    second.activity(&setup, &host).await?;
    let (quinn, remy, lead, reviewer) = standing_members(&broker, &setup).await?;
    let recipient = broker.work("remy").await?;
    let delivery = quinn.send(&private_request(&lead, "review-before-offer")).await?;
    let id = delivery
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("handoff"))?;
    let task = crate::handoff::automatic_task_id(id);
    let control = async |admin: &Operator, revision, action: &str| -> Result<ControlHandoffResponse> {
        let request = ControlHandoffRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            handoff_id: Some(id.into()),
            expected_revision: Some(revision),
            action: Some(action.into()),
            reason: Some("Check the requested role".into()),
            request_id: Some(format!("delivery-{revision}")),
        };
        let bytes = send(&app, admin, CONTROL, "", &request, StatusCode::OK).await?;
        Ok(ControlHandoffResponse::decode_from_slice(&bytes)?)
    };
    control(&first, 1, "request_review").await?;
    host.reconcile(0).await?;
    assert!(setup.task_actors(&task).await?.is_empty());
    let offer = OfferPrivateWorkRequest {
        offer: OfferWorkRequest {
            correlation_id: Some(id.into()),
            ..offer()
        }
        .into(),
        recipient_agent_id: Some("remy".into()),
    };
    send(&app, &second, WORK, "OfferPrivateWork", &offer, StatusCode::CONFLICT).await?;
    assert_eq!(
        control(&second, 2, "approve_delivery").await?.entry.status.as_deref(),
        Some("accepted")
    );
    host.reconcile(1).await?;
    let matching = worker_list(3, true);
    let before = recipient.list_eligible_work(&matching).await?;
    assert_eq!(before.offers.len(), 1);
    let claim = claim_private(&task, 1, &reviewer.attachment.attachment_ref);

    // Reverse the actors for the next decision. Approval of an earlier review
    // must not imply approval of a new one on the same handoff.
    control(&second, 3, "request_review").await?;
    assert!(recipient.list_eligible_work(&matching).await?.offers.is_empty());
    assert!(recipient.claim_private_work(&claim).await.is_err_and(denied));
    let withheld = remy
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            ..Default::default()
        })
        .await?;
    assert!(!withheld.batch.is_set());
    assert!(withheld.messages.is_empty());
    assert_eq!(
        control(&first, 4, "approve_delivery").await?.entry.status.as_deref(),
        Some("queued")
    );
    assert_eq!(recipient.list_eligible_work(&matching).await?, before);
    assert_eq!(recipient.claim_private_work(&claim).await?.work.fencing_token, Some(1));
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
