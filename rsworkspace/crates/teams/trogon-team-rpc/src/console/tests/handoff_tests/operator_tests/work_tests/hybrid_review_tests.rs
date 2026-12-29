mod standing;

use super::super::super::{agent, denied, receive};
use super::*;
use crate::console::constants::CHANNEL;
use anyhow::ensure;
use std::{
    num::{NonZeroU32, NonZeroU64},
    time::Duration,
};
use trogon_peer_context::PeerContext;
use trogon_team_rpc::{ClaimedAssignment, run_attached, run_claimed};
use trogonai_proto::peers::v1alpha1 as peer;

const CHANNEL_NOTE: &str = "reviewer queue is open";
const CHECK: &str = "Verify that replaying a synthetic retry has no additional effect";

fn channel_id() -> Option<String> {
    Some("release".into())
}

fn list_channels() -> ListChannelsRequest {
    ListChannelsRequest {
        page_size: None,
        after_channel_id: None,
        project_id: setup::project().into(),
        team_id: setup::team().into(),
    }
}

fn read_channel() -> ReadChannelRequest {
    ReadChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: channel_id(),
        limit: Some(8),
        after_revision: None,
    }
}

fn without_private(body: &[u8], private: &str) {
    assert!(!String::from_utf8_lossy(body).contains(private));
}

#[tokio::test]
async fn three_agents_hybrid_review_keeps_private_acp_turns_off_channel() -> Result<()> {
    verify_review(false).await
}

#[tokio::test]
async fn three_agents_hybrid_review_selects_sage_by_standing_private_role() -> Result<()> {
    verify_review(true).await
}

async fn review_host(setup: &Setup, automatic: bool) -> Result<Arc<Host>> {
    if automatic {
        team_limits_tests::limited_role_host(setup, 1, true).await
    } else {
        setup.work_host().await
    }
}

async fn verify_review(automatic: bool) -> Result<()> {
    let private = agent::assignment_text().await?;
    ensure!(
        !CHANNEL_NOTE.contains(private.as_str()) && !private.contains(CHANNEL_NOTE),
        "fixture texts must stay distinct"
    );

    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_sage(jetstream::new(service.clone())).await?;
    let host = review_host(&setup, automatic).await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;

    let create = CreateChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: channel_id(),
    };
    send(&app, &operator, CHANNEL, "CreateChannel", &create, StatusCode::OK).await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let sage = broker.rpc("sage").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let helper = sage.enroll(&enrollment("sage", "one")).await?;

    let remy_channels = broker.channels("remy").await?;
    let sage_channels = broker.channels("sage").await?;
    let remy_listed = remy_channels.list_channels(&list_channels()).await?;
    let sage_listed = sage_channels.list_channels(&list_channels()).await?;
    assert_eq!(remy_listed.channels, sage_listed.channels);
    assert_eq!(remy_listed.channels.len(), 1);
    assert_eq!(remy_listed.channels[0].channel_id, channel_id());
    assert_eq!(remy_listed.channels[0].joined, Some(false));

    let join = |revision| JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: channel_id(),
        expected_revision: Some(revision),
    };
    assert_eq!(remy_channels.join_channel(&join(1)).await?.revision, Some(2));
    assert_eq!(sage_channels.join_channel(&join(2)).await?.revision, Some(3));
    let shared = remy_channels.list_channels(&list_channels()).await?;
    assert_eq!(shared, sage_channels.list_channels(&list_channels()).await?);
    assert_eq!(shared.channels[0].joined, Some(true));

    let mut send_private = assignment(&lead, &reviewer, "hybrid-acp-1");
    send_private.text = Some(private.clone());
    let accepted = quinn.send(&send_private).await?;
    assert_eq!(quinn.send(&send_private).await?, accepted);
    host.reconcile(0).await?;
    let prepared = receive(&remy, &reviewer).await?;
    let request_id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing private request id"))?
        .to_owned();
    assert_eq!(prepared.batch.message_ids, [request_id.as_str()]);
    ensure!(
        prepared.messages[0].text.as_deref() == Some(private.as_str()),
        "unexpected reviewer input"
    );
    let sage_batch = sage
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: helper.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await?;
    assert!(!sage_batch.batch.is_set());
    assert!(sage_batch.messages.is_empty());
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

    let note = PostToChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: channel_id(),
        expected_revision: Some(3),
        request_id: Some("queue-open".into()),
        text: Some(CHANNEL_NOTE.into()),
        mentions: vec!["agent:sage".into()],
        reply_to: None,
    };
    let posted = remy_channels.post_to_channel(&note).await?;
    assert_eq!(remy_channels.post_to_channel(&note).await?, posted);
    let remy_page = remy_channels.read_channel(&read_channel()).await?;
    let sage_page = sage_channels.read_channel(&read_channel()).await?;
    assert_eq!(remy_page.posts, sage_page.posts);
    assert_eq!(remy_page.posts.len(), 1);
    assert_eq!(remy_page.posts[0].text.as_deref(), Some(CHANNEL_NOTE));
    without_private(&remy_page.encode_to_vec(), &private);
    without_private(&sage_page.encode_to_vec(), &private);

    let frame = PeerContext::render(&prepared.batch, &prepared.messages)?;
    let (mut review, reviewed) =
        agent::reviewer(broker.reviewer().await?, broker.service().await?, private.clone()).await?;
    review.prompt(&request_id, frame.as_str()).await?;
    reviewed.await??;
    drop(review);
    // Only a separate, non-sensitive check is addressed to the tester.
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let helper = sage.enroll(&enrollment("sage", "one")).await?;
    setup.grant("sage").await?;
    let (check, policy_revision) = if automatic {
        let policy = standing::remy_to_sage_policy()?;
        let policies = trogon_team_nats::PrivateOfferPolicies::open(&setup.js).await?;
        let revision = policies.publish(&policy).await?;
        sage.heartbeat(&standing::ready_role(&helper, "reviewer", 3)).await?;
        (standing::role_check(&reviewer, "hybrid-check"), Some(revision))
    } else {
        let mut request = assignment(&reviewer, &helper, "hybrid-check");
        request.text = Some(CHECK.into());
        (request, None)
    };
    let checked = remy.send(&check).await?;
    assert_eq!(remy.send(&check).await?, checked);
    assert_eq!(checked.message.recipient_peer_id, helper.peer_id);
    let check_id = checked
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing check"))?;
    remy.acknowledge_batch(&peer::AcknowledgeBatchRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
        batch_id: prepared.batch.batch_id.clone(),
    })
    .await?;
    host.reconcile(1).await?;
    let sage_work = broker.work("sage").await?;
    let held = if let Some(revision) = policy_revision {
        let remy_work = broker.work("remy").await?;
        assert!(remy_work.list_eligible_work(&list()).await.is_err_and(denied));
        standing::claim(&sage_work, &private, &setup, &helper, &sage, &check_id, revision).await?
    } else {
        let verification = OfferWorkRequest {
            correlation_id: Some(check_id.clone()),
            ..offer()
        };
        let offered = send(&app, &operator, WORK, "OfferWork", &verification, StatusCode::OK).await?;
        without_private(&offered, &private);
        assert_eq!(
            send(&app, &operator, WORK, "OfferWork", &verification, StatusCode::OK).await?,
            offered
        );
        let remy_work = broker.work("remy").await?;
        assert!(remy_work.list_eligible_work(&list()).await.is_err_and(denied));
        let claimed = trogon_team_rpc::claim_next_for_role(&sage_work, setup::project(), setup::team(), "reviewer", 3)
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing sage claim"))?;
        assert_eq!(claimed.holder_id.as_deref(), Some("sage"));
        assert_eq!(claimed.status.as_deref(), Some("claimed"));
        assert_eq!(claimed.fencing_token, Some(1));
        assert!(
            trogon_team_rpc::claim_next_for_role(&sage_work, setup::project(), setup::team(), "reviewer", 3)
                .await?
                .is_none()
        );
        ClaimedAssignment {
            task: GetWorkRequest {
                project_id: setup::project().into(),
                team_id: setup::team().into(),
                task_id: verification.task_id,
            },
            revision: claimed
                .revision
                .and_then(NonZeroU64::new)
                .ok_or_else(|| anyhow::anyhow!("missing revision"))?,
            fencing_token: claimed
                .fencing_token
                .and_then(NonZeroU64::new)
                .ok_or_else(|| anyhow::anyhow!("missing fence"))?,
        }
    };
    let (mut tester, tested) = agent::sage(broker.sage().await?, broker.service().await?, CHECK.into()).await?;
    let test = run_claimed(
        &sage,
        &helper.attachment.attachment_ref,
        &sage_work,
        &held,
        async |id, frame| {
            ensure!(
                id == check_id && !frame.contains(private.as_str()),
                "private text reached tester"
            );
            tester.prompt(id, frame).await
        },
    );
    tokio::time::timeout(Duration::from_secs(115), test).await??;
    let verification_reply = tested.await??;
    let body = send(&app, &operator, WORK, "GetWork", &held.task, StatusCode::OK).await?;
    without_private(&body, &private);
    without_private(&body, &verification_reply);
    let read = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(read.work.status.as_deref(), Some("completed"));
    assert_eq!(read.work.result_correlation_id.as_deref(), Some(check_id.as_str()));
    assert_eq!(read.work.result_id, read.work.result_evidence_ref);
    assert_eq!(read.work.holder_id.as_deref(), Some("sage"));

    if automatic {
        let task = crate::handoff::automatic_task_id(&check_id);
        assert_eq!(read.work.private_recipient_agent_id.as_deref(), Some("sage"));
        let actors = setup.task_actors(&task).await?;
        assert_eq!(actors.first(), Some(&("service".into(), "team-private-offers".into())));
        assert_eq!(actors.iter().filter(|(kind, _)| kind == "service").count(), 1);
        assert!(actors.iter().skip(1).all(|(kind, id)| kind == "agent" && id == "sage"));
    }

    // Stop before delivering the verification result. The new host must
    // recover the completed Work and the outstanding private reply separately.
    drop(remy);
    drop(app);
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    drop(host);
    service.drain().await?;
    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = review_host(&setup, automatic).await?;
    let peers = host.register(&replacement).await?;
    let channels = host.register_channels(&replacement).await?;
    let work = host.register_work(&replacement).await?;
    setup.js.query_account().await?;
    let app = operator.router(&setup, &host);
    let recovered = send(&app, &operator, WORK, "GetWork", &held.task, StatusCode::OK).await?;
    assert_eq!(GetWorkResponse::decode_from_slice(&recovered)?, read);
    if automatic {
        let grant = read_role_grant(&app, &operator, "sage").await?;
        assert_eq!(grant.reserved_claim_budget, Some(0));
        assert_eq!(grant.work_usage.active_claims, Some(0));
        assert_eq!(grant.work_usage.completed_units, Some(3));
        assert_eq!(grant.work_usage.cumulative_limit, Some(100));
        let body = grant.encode_to_vec();
        without_private(&body, &private);
        without_private(&body, CHECK);
        without_private(&body, &verification_reply);
    }
    host.reconcile(0).await?;
    host.reconcile(1).await?;
    let remy = broker.rpc("remy").await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let (mut revise, revised) = agent::reviewer(
        broker.reviewer().await?,
        broker.service().await?,
        verification_reply.clone(),
    )
    .await?;
    let worker = run_attached(
        &remy,
        &reviewer.attachment.attachment_ref,
        NonZeroU32::MIN,
        async |id, frame| {
            ensure!(
                Some(id) == read.work.result_id.as_deref(),
                "verification receipt mismatch"
            );
            let answer = revise.prompt(id, frame).await?;
            let mut reply = assignment(&reviewer, &lead, &format!("managed-reply-{request_id}"));
            reply.reply_to_message_id = Some(request_id.clone());
            reply.text = Some(answer.clone());
            remy.send(&reply).await?;
            Ok(answer)
        },
    );
    tokio::time::timeout(Duration::from_secs(115), worker).await??;
    let expected = revised.await??;
    host.reconcile(3).await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let (mut receive_turn, received) =
        agent::lead(broker.lead().await?, broker.service().await?, expected.clone()).await?;
    let quinn_worker = run_attached(
        &quinn,
        &lead.attachment.attachment_ref,
        NonZeroU32::MIN,
        async |id, frame| {
            ensure!(
                !frame.contains(private.as_str()),
                "private assignment leaked to Quinn reply turn"
            );
            ensure!(!frame.contains(CHANNEL_NOTE), "channel note leaked into Quinn turn");
            receive_turn.prompt(id, frame).await
        },
    );
    tokio::time::timeout(Duration::from_secs(115), quinn_worker).await??;
    received.await??;
    host.reconcile(4).await?;

    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let receipt = quinn
        .status(&peer::StatusRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
            idempotency_key: send_private.idempotency_key.clone(),
        })
        .await?;
    assert_eq!(receipt.message.message_id.as_deref(), Some(request_id.as_str()));
    assert_eq!(
        receipt.status.and_then(|status| status.as_known()),
        Some(peer::MessageStatus::MESSAGE_STATUS_APPLICATION_ACKNOWLEDGED)
    );
    assert!(receipt.queued_until_ms.is_none());

    let activity = operator.activity(&setup, &host).await?;
    without_private(&activity.encode_to_vec(), &private);
    without_private(&activity.encode_to_vec(), &verification_reply);
    without_private(&activity.encode_to_vec(), &expected);
    assert_eq!(activity.entries.len(), 4);
    assert!(
        activity
            .entries
            .iter()
            .all(|entry| entry.status.as_deref() == Some("acknowledged"))
    );
    if automatic {
        let task = crate::handoff::automatic_task_id(&check_id);
        assert!(activity.entries.iter().any(|entry| {
            entry.handoff_id.as_deref() == Some(check_id.as_str())
                && entry.automatic_task_id.as_deref() == Some(task.as_str())
                && entry.sender_agent_id.as_deref() == Some("remy")
                && entry.recipient_agent_id.as_deref() == Some("sage")
                && entry.requested_work.as_option().is_some_and(|terms| {
                    terms.role_id.as_deref() == Some("reviewer")
                        && terms.budget == Some(3)
                        && terms.required_capabilities == ["verify"]
                })
        }));
    }
    assert!(
        activity.entries.iter().any(
            |entry| entry.reply_to.as_deref() == Some(check_id.as_str()) && entry.handoff_id == read.work.result_id
        )
    );
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(request_id.as_str())
            && entry.sender_agent_id.as_deref() == Some("quinn")
            && entry.recipient_agent_id.as_deref() == Some("remy")
            && entry.status.as_deref() == Some("acknowledged")
    }));
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| {
                entry.reply_to.as_deref() == Some(request_id.as_str())
                    && entry.sender_agent_id.as_deref() == Some("remy")
                    && entry.recipient_agent_id.as_deref() == Some("quinn")
                    && entry.status.as_deref() == Some("acknowledged")
            })
            .count(),
        1
    );

    let final_channel = sage_channels.read_channel(&read_channel()).await?;
    assert_eq!(final_channel.posts.len(), 1);
    assert_eq!(final_channel.posts[0].text.as_deref(), Some(CHANNEL_NOTE));
    without_private(&final_channel.encode_to_vec(), CHECK);
    without_private(&final_channel.encode_to_vec(), &private);
    without_private(&final_channel.encode_to_vec(), &verification_reply);
    without_private(&final_channel.encode_to_vec(), &expected);

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
