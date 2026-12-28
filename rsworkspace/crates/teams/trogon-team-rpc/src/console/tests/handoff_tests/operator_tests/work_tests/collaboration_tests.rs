use super::super::super::{agent, denied, receive};
use super::*;
use anyhow::{Context, ensure};
use std::{
    num::{NonZeroU32, NonZeroU64},
    time::Duration,
};
use trogon_peer_nats::PeerRpcClient;
use trogon_team_rpc::{ClaimedAssignment, WorkRpcClient, run_attached, run_claimed};
use trogonai_proto::peers::v1alpha1 as peer;

const SPEC: &str = "Write the payment retry specification";
const REVIEW: &str = "Confirm retry idempotency without private payer details";
const REVISION: &str = "Revise the implementation using the independent review evidence";
const FINAL_EVIDENCE: &str = "final-collaboration-result";

fn stage(task: &str, offer_id: &str, correlation: &str, evidence: &str) -> OfferWorkRequest {
    OfferWorkRequest {
        task_id: Some(task.into()),
        offer_id: Some(offer_id.into()),
        correlation_id: Some(correlation.into()),
        evidence_ref: Some(evidence.into()),
        ..offer()
    }
}

fn bound(draft: OfferWorkRequest, recipient: &str) -> OfferPrivateWorkRequest {
    OfferPrivateWorkRequest {
        offer: draft.into(),
        recipient_agent_id: Some(recipient.into()),
    }
}

fn claim_for(task: &str, revision: u64) -> ClaimWorkRequest {
    ClaimWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: Some(task.into()),
        role_id: offer().role_id,
        budget: Some(3),
        expected_revision: Some(revision),
    }
}

fn private_claim(claim: ClaimWorkRequest, attachment: &peer::AttachmentRef) -> ClaimPrivateWorkRequest {
    ClaimPrivateWorkRequest {
        claim: claim.into(),
        peer_id: attachment.peer_id.clone(),
        connector_id: attachment.connector_id.clone(),
        generation: attachment.generation,
    }
}

fn get(task: &str) -> GetWorkRequest {
    GetWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: Some(task.into()),
    }
}

fn without_secret(body: &[u8], secret: &str) {
    assert!(!String::from_utf8_lossy(body).contains(secret));
}

async fn post_bound(app: &Router, operator: &Operator, offer: &OfferWorkRequest, recipient: &str) -> Result<Vec<u8>> {
    let request = bound(offer.clone(), recipient);
    let posted = send(app, operator, WORK, "OfferPrivateWork", &request, StatusCode::OK).await?;
    assert_eq!(
        send(app, operator, WORK, "OfferPrivateWork", &request, StatusCode::OK).await?,
        posted
    );
    Ok(posted)
}

async fn claim_bound(
    work: &WorkRpcClient,
    task: &str,
    revision: u64,
    attachment: &peer::AttachmentRef,
    holder: &str,
) -> Result<ClaimedAssignment> {
    let held = work
        .claim_private_work(&private_claim(claim_for(task, revision), attachment))
        .await
        .with_context(|| format!("claim {task}"))?;
    assert_eq!(held.work.status.as_deref(), Some("claimed"));
    assert_eq!(held.work.holder_id.as_deref(), Some(holder));
    assert_eq!(held.work.fencing_token, Some(1));
    assert_eq!(held.work.private_recipient_agent_id.as_deref(), Some(holder));
    Ok(ClaimedAssignment {
        task: get(task),
        revision: NonZeroU64::new(held.work.revision.ok_or_else(|| anyhow::anyhow!("missing revision"))?)
            .ok_or_else(|| anyhow::anyhow!("zero revision"))?,
        fencing_token: NonZeroU64::new(
            held.work
                .fencing_token
                .ok_or_else(|| anyhow::anyhow!("missing fence"))?,
        )
        .ok_or_else(|| anyhow::anyhow!("zero fence"))?,
    })
}

async fn complete_synthetic(
    work: &WorkRpcClient,
    held: &ClaimedAssignment,
    result_id: &str,
    evidence: &str,
    correlation: &str,
) -> Result<()> {
    let complete = CompleteWorkRequest {
        project_id: held.task.project_id.clone(),
        team_id: held.task.team_id.clone(),
        task_id: held.task.task_id.clone(),
        expected_revision: Some(held.revision.get()),
        fencing_token: Some(held.fencing_token.get()),
        result_id: Some(result_id.into()),
        correlation_id: Some(correlation.into()),
        evidence_ref: Some(evidence.into()),
    };
    let ack = work.complete_work(&complete).await?;
    assert_eq!(ack.work.status.as_deref(), Some("completed"));
    assert_eq!(work.complete_work(&complete).await?, ack);
    Ok(())
}

// Re-enrollment can return the previous attachment with only a fraction
// of its lease left after another Agent's model turn. Renew before the
// next stage, just as a connected worker does while idle.
async fn resume(client: &PeerRpcClient, agent: &str) -> Result<peer::EnrollResponse> {
    let session = client.enroll(&enrollment(agent, "one")).await?;
    client
        .heartbeat(&peer::HeartbeatRequest {
            attachment_ref: session.attachment.attachment_ref.clone(),
            availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_READY.into()),
            delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_ON_USER_PROMPT.into()),
            ..Default::default()
        })
        .await?;
    Ok(session)
}

async fn ack_inbox(client: &PeerRpcClient, enrollment: &peer::EnrollResponse) -> Result<()> {
    let prepared = receive(client, enrollment).await?;
    client
        .acknowledge_batch(&peer::AcknowledgeBatchRequest {
            attachment_ref: enrollment.attachment.attachment_ref.clone(),
            batch_id: prepared.batch.batch_id.clone(),
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn three_agents_private_collaboration_keeps_implementation_off_activity() -> Result<()> {
    let private = agent::assignment_text().await?;
    ensure!(
        ![SPEC, REVIEW, REVISION, FINAL_EVIDENCE]
            .iter()
            .any(|text| text.contains(private.as_str()) || private.contains(text)),
        "fixture texts must stay distinct"
    );

    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_sage(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let sage = broker.rpc("sage").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let helper = sage.enroll(&enrollment("sage", "one")).await?;
    setup.grant("remy").await?;
    setup.grant("sage").await?;
    let remy_work = broker.work("remy").await?;
    let sage_work = broker.work("sage").await?;

    // 1. Specification: Quinn asks Remy for a specification over a bound signed offer.
    let mut specify = assignment(&lead, &reviewer, "collab-spec");
    specify.text = Some(SPEC.into());
    let specified = quinn.send(&specify).await?;
    assert_eq!(quinn.send(&specify).await?, specified);
    let spec_id = specified
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing specification request id"))?;
    host.reconcile(0).await?;
    let spec_offer = stage("spec-1", "offer-spec", &spec_id, "spec-input");
    let posted = post_bound(&app, &operator, &spec_offer, "remy").await?;
    without_secret(&posted, &private);
    assert!(sage_work.list_eligible_work(&list()).await?.offers.is_empty());
    assert!(sage_work.get_work(&get("spec-1")).await.is_err_and(denied));
    let prepared = receive(&remy, &reviewer).await?;
    assert_eq!(prepared.batch.message_ids, [spec_id.as_str()]);
    assert_eq!(prepared.messages[0].text.as_deref(), Some(SPEC));
    let held = claim_bound(&remy_work, "spec-1", 1, &reviewer.attachment.attachment_ref, "remy").await?;
    assert!(
        sage_work
            .claim_private_work(&private_claim(
                claim_for("spec-1", 1),
                &helper.attachment.attachment_ref
            ))
            .await
            .is_err_and(denied)
    );
    complete_synthetic(&remy_work, &held, "spec-result", "spec-output", &spec_id).await?;
    remy.acknowledge_batch(&peer::AcknowledgeBatchRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
        batch_id: prepared.batch.batch_id.clone(),
    })
    .await?;
    host.reconcile(1).await?;

    // 2. Private implementation: only Remy may claim the secret assignment.
    let reviewer = resume(&remy, "remy").await?;
    let mut implement = assignment(&lead, &reviewer, "collab-impl");
    implement.text = Some(private.clone());
    let accepted = quinn.send(&implement).await?;
    assert_eq!(quinn.send(&implement).await?, accepted);
    let impl_id = accepted
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing implementation request id"))?;
    host.reconcile(2).await?;
    let impl_offer = stage("impl-1", "offer-impl", &impl_id, "impl-input");
    let posted = post_bound(&app, &operator, &impl_offer, "remy").await?;
    without_secret(&posted, &private);
    assert!(sage_work.list_eligible_work(&list()).await?.offers.is_empty());
    assert!(sage_work.get_work(&get("impl-1")).await.is_err_and(denied));
    assert!(
        sage.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: helper.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await?
        .messages
        .is_empty()
    );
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
    let held = claim_bound(&remy_work, "impl-1", 1, &reviewer.attachment.attachment_ref, "remy").await?;
    assert!(
        sage_work
            .claim_private_work(&private_claim(
                claim_for("impl-1", 1),
                &helper.attachment.attachment_ref
            ))
            .await
            .is_err_and(denied)
    );
    let (mut implement_turn, implemented) =
        agent::reviewer(broker.reviewer().await?, broker.service().await?, private.clone()).await?;
    let implementation = run_claimed(
        &remy,
        &reviewer.attachment.attachment_ref,
        &remy_work,
        &held,
        async |id, frame| {
            ensure!(
                id == impl_id && frame.contains(private.as_str()),
                "wrong implementation input"
            );
            implement_turn.prompt(id, frame).await
        },
    );
    tokio::time::timeout(Duration::from_secs(115), implementation).await??;
    let implementation_reply = implemented.await??;
    drop(implement_turn);
    let body = send(&app, &operator, WORK, "GetWork", &get("impl-1"), StatusCode::OK).await?;
    without_secret(&body, &private);
    without_secret(&body, &implementation_reply);
    let read = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(read.work.status.as_deref(), Some("completed"));
    assert_eq!(read.work.result_correlation_id.as_deref(), Some(impl_id.as_str()));
    assert_eq!(read.work.holder_id.as_deref(), Some("remy"));
    host.reconcile(3).await?;
    let lead = resume(&quinn, "quinn").await?;
    ack_inbox(&quinn, &lead).await?;

    // 3. Review: Remy escalates a synthetic question. Sage never sees the private text.
    let reviewer = resume(&remy, "remy").await?;
    let helper = resume(&sage, "sage").await?;
    let mut review = assignment(&reviewer, &helper, "collab-review");
    review.text = Some(REVIEW.into());
    let reviewed = remy.send(&review).await?;
    assert_eq!(remy.send(&review).await?, reviewed);
    let review_id = reviewed
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing review request id"))?;
    host.reconcile(4).await?;
    let review_offer = stage("review-1", "offer-review", &review_id, "review-input");
    let posted = post_bound(&app, &operator, &review_offer, "sage").await?;
    without_secret(&posted, &private);
    without_secret(&posted, &implementation_reply);
    assert!(remy_work.list_eligible_work(&list()).await?.offers.is_empty());
    assert!(remy_work.get_work(&get("review-1")).await.is_err_and(denied));
    let held = claim_bound(&sage_work, "review-1", 1, &helper.attachment.attachment_ref, "sage").await?;
    assert!(
        remy_work
            .claim_private_work(&private_claim(
                claim_for("review-1", 1),
                &reviewer.attachment.attachment_ref
            ))
            .await
            .is_err_and(denied)
    );
    let (mut review_turn, reviewed_reply) =
        agent::sage(broker.sage().await?, broker.service().await?, REVIEW.into()).await?;
    let review_work = run_claimed(
        &sage,
        &helper.attachment.attachment_ref,
        &sage_work,
        &held,
        async |id, frame| {
            ensure!(
                id == review_id && !frame.contains(private.as_str()) && !frame.contains(implementation_reply.as_str()),
                "private implementation reached the reviewer"
            );
            review_turn.prompt(id, frame).await
        },
    );
    tokio::time::timeout(Duration::from_secs(115), review_work).await??;
    let review_reply = reviewed_reply.await??;
    drop(review_turn);
    let body = send(&app, &operator, WORK, "GetWork", &get("review-1"), StatusCode::OK).await?;
    without_secret(&body, &private);
    without_secret(&body, &implementation_reply);
    without_secret(&body, &review_reply);
    host.reconcile(5).await?;
    let reviewer = resume(&remy, "remy").await?;
    ack_inbox(&remy, &reviewer).await?;

    // 4. Revision: Quinn asks Remy to revise using only the independent review receipt.
    let lead = resume(&quinn, "quinn").await?;
    let mut revise = assignment(&lead, &reviewer, "collab-revision");
    revise.text = Some(REVISION.into());
    let revision = quinn.send(&revise).await?;
    assert_eq!(quinn.send(&revise).await?, revision);
    let revision_id = revision
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing revision request id"))?;
    host.reconcile(6).await?;
    let revision_offer = stage("revision-1", "offer-revision", &revision_id, "revision-input");
    let posted = post_bound(&app, &operator, &revision_offer, "remy").await?;
    without_secret(&posted, &private);
    let held = claim_bound(&remy_work, "revision-1", 1, &reviewer.attachment.attachment_ref, "remy").await?;
    let (mut revise_turn, revised) =
        agent::reviewer(broker.reviewer().await?, broker.service().await?, REVISION.into()).await?;
    let revision_work = run_claimed(
        &remy,
        &reviewer.attachment.attachment_ref,
        &remy_work,
        &held,
        async |id, frame| {
            ensure!(
                id == revision_id && !frame.contains(private.as_str()),
                "private implementation leaked into revision"
            );
            revise_turn.prompt(id, frame).await
        },
    );
    tokio::time::timeout(Duration::from_secs(115), revision_work).await??;
    let revision_reply = revised.await??;
    drop(revise_turn);
    let body = send(&app, &operator, WORK, "GetWork", &get("revision-1"), StatusCode::OK).await?;
    without_secret(&body, &private);
    without_secret(&body, &revision_reply);
    let revision_read = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(revision_read.work.status.as_deref(), Some("completed"));
    let revision_result = revision_read
        .work
        .result_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing revision result"))?;
    host.reconcile(7).await?;

    // 5. Final result: a distinct signed offer records the revision receipt without private text.
    let final_offer = OfferWorkRequest {
        task_id: Some("final-result".into()),
        offer_id: Some("offer-final-result".into()),
        correlation_id: Some(revision_result.clone()),
        evidence_ref: Some("final-input".into()),
        ..offer()
    };
    let posted = send(&app, &operator, WORK, "OfferWork", &final_offer, StatusCode::OK).await?;
    without_secret(&posted, &private);
    without_secret(&posted, &revision_reply);
    assert_eq!(
        send(&app, &operator, WORK, "OfferWork", &final_offer, StatusCode::OK).await?,
        posted
    );
    let claimed = trogon_team_rpc::claim_next_for_role(&remy_work, setup::project(), setup::team(), "reviewer", 3)
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing final claim"))?;
    assert_eq!(claimed.task_id.as_deref(), Some("final-result"));
    assert_eq!(claimed.holder_id.as_deref(), Some("remy"));
    complete_synthetic(
        &remy_work,
        &ClaimedAssignment {
            task: get("final-result"),
            revision: NonZeroU64::new(claimed.revision.ok_or_else(|| anyhow::anyhow!("missing revision"))?)
                .ok_or_else(|| anyhow::anyhow!("zero revision"))?,
            fencing_token: NonZeroU64::new(claimed.fencing_token.ok_or_else(|| anyhow::anyhow!("missing fence"))?)
                .ok_or_else(|| anyhow::anyhow!("zero fence"))?,
        },
        "final-result-id",
        FINAL_EVIDENCE,
        &revision_result,
    )
    .await?;
    let body = send(&app, &operator, WORK, "GetWork", &get("final-result"), StatusCode::OK).await?;
    without_secret(&body, &private);
    without_secret(&body, &revision_reply);
    let final_read = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(final_read.work.status.as_deref(), Some("completed"));
    assert_eq!(
        final_read.work.result_correlation_id.as_deref(),
        Some(revision_result.as_str())
    );
    assert_eq!(final_read.work.result_evidence_ref.as_deref(), Some(FINAL_EVIDENCE));

    let lead = resume(&quinn, "quinn").await?;
    let (mut receive_turn, received) =
        agent::lead(broker.lead().await?, broker.service().await?, revision_reply.clone()).await?;
    let quinn_worker = run_attached(
        &quinn,
        &lead.attachment.attachment_ref,
        NonZeroU32::MIN,
        async |id, frame| {
            ensure!(
                !frame.contains(private.as_str()),
                "private implementation leaked to Quinn's final turn"
            );
            ensure!(id == revision_result, "final reply mismatch");
            receive_turn.prompt(id, frame).await
        },
    );
    tokio::time::timeout(Duration::from_secs(115), quinn_worker).await??;
    received.await??;
    host.reconcile(8).await?;

    let activity = operator.activity(&setup, &host).await?;
    without_secret(&activity.encode_to_vec(), &private);
    without_secret(&activity.encode_to_vec(), &implementation_reply);
    without_secret(&activity.encode_to_vec(), &review_reply);
    without_secret(&activity.encode_to_vec(), &revision_reply);
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(impl_id.as_str())
            && entry.sender_agent_id.as_deref() == Some("quinn")
            && entry.recipient_agent_id.as_deref() == Some("remy")
    }));
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(review_id.as_str())
            && entry.sender_agent_id.as_deref() == Some("remy")
            && entry.recipient_agent_id.as_deref() == Some("sage")
    }));
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(revision_id.as_str())
            && entry.sender_agent_id.as_deref() == Some("quinn")
            && entry.recipient_agent_id.as_deref() == Some("remy")
    }));
    assert!(
        activity
            .entries
            .iter()
            .filter(|entry| entry.reply_to.as_deref() == Some(revision_id.as_str()))
            .any(|entry| {
                entry.sender_agent_id.as_deref() == Some("remy")
                    && entry.recipient_agent_id.as_deref() == Some("quinn")
                    && entry.status.as_deref() == Some("acknowledged")
            })
    );

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
