use super::*;

#[tokio::test]
async fn remy_broker_claims_as_bound_sage_and_restricts_completion() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::with_callers(jetstream::new(service.clone()), &[("quinn", "quinn"), ("remy", "sage")]).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;
    send(&app, &operator, WORK, "OfferWork", &offer(), StatusCode::OK).await?;

    broker.rpc("remy").await?.enroll(&enrollment("remy", "one")).await?;
    broker.rpc("quinn").await?.enroll(&enrollment("quinn", "one")).await?;
    // Grant follows the Session Agent, not the broker caller principal.
    setup.grant("sage").await?;
    setup.grant("quinn").await?;

    let remy = broker.work("remy").await?;
    let quinn = broker.work("quinn").await?;
    let claimed = trogon_team_rpc::claim_next_for_role(&remy, setup::project(), setup::team(), "reviewer", 3)
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing remy claim for bound sage"))?;
    assert_eq!(claimed.holder_id.as_deref(), Some("sage"));
    assert_eq!(claimed.acting_agent_id.as_deref(), Some("sage"));
    assert_eq!(claimed.status.as_deref(), Some("claimed"));
    assert_eq!(claimed.fencing_token, Some(1));
    assert_eq!(claimed.revision, Some(2));
    assert_eq!(claimed.task_id, offer().task_id);
    assert!(
        trogon_team_rpc::claim_next_for_role(&remy, setup::project(), setup::team(), "reviewer", 3)
            .await?
            .is_none()
    );

    let result = CompleteWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
        expected_revision: claimed.revision,
        fencing_token: claimed.fencing_token,
        result_id: Some("result-bound-1".into()),
        correlation_id: offer().correlation_id,
        evidence_ref: Some("output-bound-1".into()),
    };
    assert!(quinn.complete_work(&result).await.is_err_and(denied));
    let ack = remy.complete_work(&result).await?;
    assert_eq!(ack.work.status.as_deref(), Some("completed"));
    assert_eq!(ack.work.holder_id.as_deref(), Some("sage"));
    assert_eq!(ack.work.result_id.as_deref(), Some("result-bound-1"));
    assert_eq!(remy.complete_work(&result).await?, ack);

    let get = GetWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
    };
    let body = send(&app, &operator, WORK, "GetWork", &get, StatusCode::OK).await?;
    let read = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(read.work.acting_agent_id, None);
    assert_eq!(read.work.status.as_deref(), Some("completed"));
    assert_eq!(read.work.holder_id.as_deref(), Some("sage"));
    assert_eq!(read.work.result_id.as_deref(), Some("result-bound-1"));
    assert_eq!(read.work.result_evidence_ref.as_deref(), Some("output-bound-1"));
    assert_eq!(read.work.result_correlation_id, offer().correlation_id);

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
