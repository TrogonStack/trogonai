use super::*;
use crate::console::constants::CONTROL;
use trogon_team_rpc::WorkRpcClient;

async fn ready(work: &WorkRpcClient, expected: Option<&str>) -> Result<()> {
    let view = work.list_eligible_work(&list()).await?;
    assert_eq!(view.offers.len(), 2);
    let matches = view
        .offers
        .iter()
        .filter(|row| row.private_request_ready == Some(true))
        .map(|row| row.task_id.as_deref())
        .collect::<Vec<_>>();
    assert_eq!(matches, expected.map(|id| vec![Some(id)]).unwrap_or_default());
    Ok(())
}

#[tokio::test]
async fn private_readiness_follows_the_addressed_inbox_and_human_control() -> Result<()> {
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
    setup.grant("quinn").await?;
    setup.grant("remy").await?;
    let sender = broker.work("quinn").await?;
    let recipient = broker.work("remy").await?;
    let mut requests = Vec::new();
    for task in ["first", "second"] {
        let accepted = quinn.send(&assignment(&lead, &reviewer, task)).await?;
        let id = accepted
            .message
            .message_id
            .clone()
            .ok_or_else(|| anyhow::anyhow!("missing id"))?;
        host.reconcile(0).await?;
        let offer = OfferWorkRequest {
            task_id: Some(task.into()),
            offer_id: Some(task.into()),
            correlation_id: Some(id.clone()),
            ..offer()
        };
        send(&app, &operator, WORK, "OfferWork", &offer, StatusCode::OK).await?;
        requests.push(id);
    }
    ready(&sender, None).await?;
    ready(&recipient, Some("first")).await?;
    let [first, second] = requests.as_slice() else {
        anyhow::bail!("missing requests")
    };
    let control = |revision, action: &str| ControlHandoffRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: Some(first.clone()),
        expected_revision: Some(revision),
        action: Some(action.to_owned()),
        reason: Some("Check delivery".into()),
        request_id: Some(format!("hold-{revision}")),
    };
    send(&app, &operator, CONTROL, "", &control(1, "pause"), StatusCode::OK).await?;
    ready(&recipient, None).await?;
    send(&app, &operator, CONTROL, "", &control(2, "resume"), StatusCode::OK).await?;
    ready(&recipient, Some("first")).await?;
    let prepared = remy
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            expected_request_id: Some(first.clone()),
            ..Default::default()
        })
        .await?;
    assert_eq!(prepared.batch.message_ids, [first.as_str()]);
    ready(&recipient, Some("first")).await?;
    remy.acknowledge_batch(&peer::AcknowledgeBatchRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
        batch_id: prepared.batch.batch_id.clone(),
    })
    .await?;
    ready(&recipient, Some("second")).await?;
    let wire = recipient.list_eligible_work(&list()).await?.encode_to_vec();
    for id in [first, second] {
        assert!(!wire.windows(id.len()).any(|window| window == id.as_bytes()));
    }
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
