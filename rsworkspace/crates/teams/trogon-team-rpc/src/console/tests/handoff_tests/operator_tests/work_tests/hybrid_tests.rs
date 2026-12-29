use super::super::super::{denied, receive};
use super::*;
use crate::console::constants::CHANNEL;
use trogonai_proto::peers::v1alpha1 as peer;

const PRIVATE: &str = "Review the payment retry after a timeout";
const CHANNEL_NOTE: &str = "reviewer queue is open";
const EVIDENCE: &str = "sage-output-1";
const RESULT: &str = "result-hybrid-1";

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

fn without_private(body: &[u8]) {
    assert!(!String::from_utf8_lossy(body).contains(PRIVATE));
}

#[tokio::test]
async fn three_agents_keep_private_direct_work_and_passive_channel_separate() -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_sage(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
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

    let private = assignment(&lead, &reviewer, "hybrid-1");
    let accepted = quinn.send(&private).await?;
    assert_eq!(quinn.send(&private).await?, accepted);
    host.reconcile(0).await?;
    let prepared = receive(&remy, &reviewer).await?;
    assert_eq!(
        prepared.batch.message_ids,
        [accepted.message.message_id.as_deref().unwrap_or_default()]
    );
    assert_eq!(prepared.messages[0].text.as_deref(), Some(PRIVATE));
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
    assert!(!remy_page.posts[0].text.as_deref().unwrap_or_default().contains(PRIVATE));
    without_private(&remy_page.encode_to_vec());
    without_private(&sage_page.encode_to_vec());

    let request_id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing private request id"))?;
    let verification = OfferWorkRequest {
        correlation_id: Some(request_id.to_owned()),
        ..offer()
    };
    let offered = send(&app, &operator, WORK, "OfferWork", &verification, StatusCode::OK).await?;
    without_private(&offered);
    assert_eq!(
        send(&app, &operator, WORK, "OfferWork", &verification, StatusCode::OK).await?,
        offered
    );
    setup.grant("sage").await?;
    let sage_work = broker.work("sage").await?;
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
    let complete = CompleteWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: verification.task_id.clone(),
        expected_revision: claimed.revision,
        fencing_token: claimed.fencing_token,
        result_id: Some(RESULT.into()),
        correlation_id: claimed.correlation_id,
        evidence_ref: Some(EVIDENCE.into()),
    };
    let ack = sage_work.complete_work(&complete).await?;
    assert_eq!(ack.work.status.as_deref(), Some("completed"));
    assert_eq!(ack.work.result_evidence_ref.as_deref(), Some(EVIDENCE));
    assert_eq!(sage_work.complete_work(&complete).await?, ack);
    let get = GetWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: verification.task_id.clone(),
    };
    let body = send(&app, &operator, WORK, "GetWork", &get, StatusCode::OK).await?;
    without_private(&body);
    let read = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(read.work.result_correlation_id.as_deref(), Some(request_id));
    assert_eq!(read.work.result_id.as_deref(), Some(RESULT));
    assert_eq!(read.work.result_evidence_ref.as_deref(), Some(EVIDENCE));
    assert_eq!(read.work.holder_id.as_deref(), Some("sage"));

    let mut reply = assignment(&reviewer, &lead, &format!("managed-reply-{request_id}"));
    reply.reply_to_message_id = Some(request_id.to_owned());
    let evidence = read
        .work
        .result_evidence_ref
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing result"))?;
    reply.text = Some(format!("Verified with {evidence}"));
    let answered = remy.send(&reply).await?;
    assert_eq!(remy.send(&reply).await?, answered);
    host.reconcile(1).await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let replies = receive(&quinn, &lead).await?;
    assert_eq!(replies.messages.len(), 1);
    assert_eq!(
        replies.messages[0].metadata.reply_to_message_id.as_deref(),
        Some(request_id)
    );
    assert_eq!(
        replies.messages[0].text.as_deref(),
        Some(format!("Verified with {EVIDENCE}").as_str())
    );
    assert_eq!(receive(&quinn, &lead).await?, replies);

    let activity = operator.activity(&setup, &host).await?;
    without_private(&activity.encode_to_vec());
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(request_id)
            && entry.sender_agent_id.as_deref() == Some("quinn")
            && entry.recipient_agent_id.as_deref() == Some("remy")
    }));
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| {
                entry.reply_to.as_deref() == Some(request_id)
                    && entry.sender_agent_id.as_deref() == Some("remy")
                    && entry.recipient_agent_id.as_deref() == Some("quinn")
            })
            .count(),
        1
    );

    let final_channel = sage_channels.read_channel(&read_channel()).await?;
    assert_eq!(final_channel.posts.len(), 1);
    assert_eq!(final_channel.posts[0].text.as_deref(), Some(CHANNEL_NOTE));
    without_private(&final_channel.encode_to_vec());
    assert!(!String::from_utf8_lossy(&final_channel.encode_to_vec()).contains(EVIDENCE));

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
