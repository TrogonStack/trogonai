use super::*;
use buffa::Enumeration;
use std::num::NonZeroU32;
use trogon_peer_nats::PeerRpcClientError;
use trogon_team::{
    Budget, CapabilityId, CorrelationId, EvidenceRef, OfferId, OfferWork, RoleId, TaskId, WorkScope, WorkStreamId,
};
use trogon_team_nats::{WorkApi, WorkJetStreamStore, WorkStoreConfig};
use trogonai_proto::google::rpc::Code;

const ELIGIBLE: usize = 129;
const PAGE_SIZE: u32 = 128;

fn task_id(n: usize) -> String {
    format!("page-{n:03}")
}

fn page(page_size: Option<u32>, after_task_id: Option<String>) -> ListEligibleWorkRequest {
    ListEligibleWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        page_size,
        after_task_id,
        worker_match: Default::default(),
    }
}

fn has_code(error: PeerRpcClientError, expected: Code) -> bool {
    matches!(
        error,
        PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
            if fault.status().code == expected.to_i32()
    )
}

fn work(task: &str) -> Result<WorkStreamId> {
    Ok(WorkStreamId::try_from(WorkScope::new(
        "demo",
        "shop",
        "checkout",
        TaskId::new(task)?,
    )?)?)
}

fn offer_for(stream: WorkStreamId, offer: &str, role: &str, caps: &[&str], budget: u64) -> Result<OfferWork> {
    Ok(OfferWork::new(
        stream,
        OfferId::new(offer)?,
        RoleId::new(role)?,
        CorrelationId::new(format!("corr-{offer}"))?,
        EvidenceRef::new(format!("ev-{offer}"))?,
        caps.iter()
            .map(|cap| CapabilityId::new(*cap))
            .collect::<Result<Vec<_>, _>>()?,
        Budget::new(budget),
    ))
}

async fn seed_offers(setup: &Setup) -> Result<Vec<String>> {
    let capacity = NonZeroU32::new(16_777_216).ok_or_else(|| anyhow::anyhow!("capacity"))?;
    let config = WorkStoreConfig::new(setup::tenant(), capacity)?;
    let api = WorkApi::new(WorkJetStreamStore::open(setup.js.clone(), &config).await?);
    let mut eligible = Vec::with_capacity(ELIGIBLE);
    for n in 0..ELIGIBLE {
        let task = task_id(n);
        api.offer(offer_for(
            work(&task)?,
            &format!("offer-{n:03}"),
            "reviewer",
            &["verify"],
            if n + 1 == ELIGIBLE { 1 } else { 3 },
        )?)
        .await?;
        eligible.push(task);
    }
    // Hidden noise sorts between page-064 and page-065 when task ids are compared.
    api.offer(offer_for(
        work("page-064-hidden-role")?,
        "offer-hidden-role",
        "author",
        &["verify"],
        3,
    )?)
    .await?;
    api.offer(offer_for(
        work("page-064-hidden-cap")?,
        "offer-hidden-cap",
        "reviewer",
        &["other"],
        3,
    )?)
    .await?;
    api.offer(offer_for(
        work("page-064-hidden-budget")?,
        "offer-hidden-budget",
        "reviewer",
        &["verify"],
        10,
    )?)
    .await?;
    Ok(eligible)
}

fn assert_no_hidden(offers: &[EligibleWork]) {
    for offer in offers {
        let task = offer.task_id.as_deref().unwrap_or_default();
        assert!(
            !task.contains("hidden"),
            "discovery must not disclose hidden task {task}"
        );
        assert_eq!(offer.role_id.as_deref(), Some("reviewer"));
    }
}

#[tokio::test]
async fn paged_discovery_retains_past_128_without_leaking_hidden_offers() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let eligible = seed_offers(&setup).await?;
    assert_eq!(eligible.len(), ELIGIBLE);

    broker.rpc("remy").await?.enroll(&enrollment("remy", "one")).await?;
    setup.grant("remy").await?;
    let remy = broker.work("remy").await?;

    assert!(
        remy.list_eligible_work(&page(None, None))
            .await
            .is_err_and(|error| has_code(error, Code::RESOURCE_EXHAUSTED))
    );
    assert!(
        remy.list_eligible_work(&page(None, Some(task_id(0))))
            .await
            .is_err_and(|error| has_code(error, Code::INVALID_ARGUMENT))
    );
    for size in [0_u32, 129] {
        assert!(
            remy.list_eligible_work(&page(Some(size), None))
                .await
                .is_err_and(|error| has_code(error, Code::INVALID_ARGUMENT)),
            "page_size {size}"
        );
    }
    assert!(
        remy.list_eligible_work(&page(Some(1), Some(" ".into())))
            .await
            .is_err_and(|error| has_code(error, Code::INVALID_ARGUMENT))
    );

    let first = remy.list_eligible_work(&page(Some(PAGE_SIZE), None)).await?;
    assert_no_hidden(&first.offers);
    assert_eq!(first.offers.len(), PAGE_SIZE as usize);
    assert_eq!(
        first
            .offers
            .iter()
            .map(|offer| offer.task_id.clone().unwrap_or_default())
            .collect::<Vec<_>>(),
        eligible[..PAGE_SIZE as usize]
    );
    assert_eq!(
        first.next_after_task_id.as_deref(),
        Some(eligible[PAGE_SIZE as usize - 1].as_str())
    );

    let second = remy
        .list_eligible_work(&page(Some(PAGE_SIZE), first.next_after_task_id.clone()))
        .await?;
    assert_no_hidden(&second.offers);
    assert_eq!(second.offers.len(), 1);
    assert_eq!(second.offers[0].task_id.as_deref(), Some(eligible[128].as_str()));
    assert_eq!(second.offers[0].offer_budget, Some(1));
    assert!(second.next_after_task_id.is_none());

    // Only the last eligible offer fits. Apply the filter before both
    // legacy overflow and page slicing, without leaking a cursor for noise.
    let mut matched = worker_list(1, false);
    assert_eq!(remy.list_eligible_work(&matched).await?, second);
    matched.page_size = Some(1);
    assert_eq!(remy.list_eligible_work(&matched).await?, second);
    matched.after_task_id = Some(task_id(128));
    assert_eq!(
        remy.list_eligible_work(&matched).await?,
        ListEligibleWorkResponse::default()
    );
    assert!(remy.list_eligible_work(&worker_list(3, true)).await?.offers.is_empty());
    assert!(
        remy.list_eligible_work(&worker_list(0, false))
            .await
            .is_err_and(|error| has_code(error, Code::INVALID_ARGUMENT))
    );

    // A cursor naming a hidden task still only advances among visible offers.
    let after_hidden = remy
        .list_eligible_work(&page(Some(1), Some("page-064-hidden-role".into())))
        .await?;
    assert_no_hidden(&after_hidden.offers);
    assert_eq!(after_hidden.offers[0].task_id.as_deref(), Some("page-065"));

    let last = &second.offers[0];
    // Only the final offer fits this worker's spending limit.
    let claimed = trogon_team_rpc::claim_next_for_role(&remy, setup::project(), setup::team(), "reviewer", 1)
        .await?
        .ok_or_else(|| anyhow::anyhow!("worker missed the only affordable offer"))?;
    assert_eq!(claimed.task_id, last.task_id);
    assert_eq!(claimed.holder_id.as_deref(), Some("remy"));
    assert_eq!(claimed.claim_budget, last.offer_budget);

    let after_claim = remy
        .list_eligible_work(&page(Some(PAGE_SIZE), first.next_after_task_id.clone()))
        .await?;
    assert!(after_claim.offers.is_empty());
    assert!(after_claim.next_after_task_id.is_none());

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
