use super::super::{denied, receive};
use super::*;
use trogonai_proto::peers::v1alpha1 as peer;

const PRIVATE: &str = "Remy to Sage: confirm payer token before retry";
const CHANNEL_NOTE: &str = "release window is open for all reviewers";
const REPLY: &str = "Sage to Remy: token confirmed without exposing payer";

fn channel_id() -> Option<String> {
    Some("release".into())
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
    assert!(!String::from_utf8_lossy(body).contains(REPLY));
}

#[tokio::test]
async fn remy_sage_private_replies_stay_off_quinn_while_all_three_share_channel() -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_sage(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;
    let app = operator.router(&setup, &host);

    let create = CreateChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: channel_id(),
    };
    channel_tests::invoke(&app, &operator, "CreateChannel", &create, StatusCode::OK).await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let sage = broker.rpc("sage").await?;
    assert!(quinn.enroll(&enrollment("remy", "one")).await.is_err_and(denied));
    assert!(quinn.enroll(&enrollment("sage", "one")).await.is_err_and(denied));
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let helper = sage.enroll(&enrollment("sage", "one")).await?;

    let quinn_channels = broker.channels("quinn").await?;
    let remy_channels = broker.channels("remy").await?;
    let sage_channels = broker.channels("sage").await?;
    let join = |revision| JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: channel_id(),
        expected_revision: Some(revision),
    };
    assert_eq!(quinn_channels.join_channel(&join(1)).await?.revision, Some(2));
    assert_eq!(remy_channels.join_channel(&join(2)).await?.revision, Some(3));
    assert_eq!(sage_channels.join_channel(&join(3)).await?.revision, Some(4));

    let mut private = assignment(&reviewer, &helper, "group-private-1");
    private.text = Some(PRIVATE.into());
    let accepted = remy.send(&private).await?;
    assert_eq!(remy.send(&private).await?, accepted);
    host.reconcile(0).await?;
    let request_id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing private request id"))?;

    let quinn_batch = quinn
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await?;
    assert!(!quinn_batch.batch.is_set());
    assert!(quinn_batch.messages.is_empty());
    without_private(&quinn_batch.encode_to_vec());
    assert!(
        quinn
            .prepare_batch(&peer::PrepareBatchRequest {
                attachment_ref: reviewer.attachment.attachment_ref.clone(),
                prompt_id: None,
                expected_request_id: None,
                reserve_turn_for: None,
            })
            .await
            .is_err_and(denied)
    );
    assert!(
        quinn
            .prepare_batch(&peer::PrepareBatchRequest {
                attachment_ref: helper.attachment.attachment_ref.clone(),
                prompt_id: None,
                expected_request_id: None,
                reserve_turn_for: None,
            })
            .await
            .is_err_and(denied)
    );
    let mut forged = assignment(&reviewer, &helper, "quinn-forged-remy");
    forged.attachment_ref = reviewer.attachment.attachment_ref.clone();
    assert!(quinn.send(&forged).await.is_err_and(denied));
    forged.attachment_ref = helper.attachment.attachment_ref.clone();
    assert!(quinn.send(&forged).await.is_err_and(denied));

    let delivered = receive(&sage, &helper).await?;
    assert_eq!(
        delivered.batch.message_ids,
        [accepted.message.message_id.as_deref().unwrap_or_default()]
    );
    assert_eq!(delivered.messages[0].text.as_deref(), Some(PRIVATE));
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

    let mut reply = assignment(&helper, &reviewer, &format!("managed-reply-{request_id}"));
    reply.reply_to_message_id = Some(request_id.to_owned());
    reply.text = Some(REPLY.into());
    let answered = sage.send(&reply).await?;
    assert_eq!(sage.send(&reply).await?, answered);
    host.reconcile(1).await?;
    let replies = receive(&remy, &reviewer).await?;
    assert_eq!(replies.messages.len(), 1);
    assert_eq!(
        replies.messages[0].metadata.reply_to_message_id.as_deref(),
        Some(request_id)
    );
    assert_eq!(replies.messages[0].text.as_deref(), Some(REPLY));
    assert_eq!(receive(&remy, &reviewer).await?, replies);

    let outsider = quinn
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await?;
    assert!(!outsider.batch.is_set());
    assert!(outsider.messages.is_empty());
    without_private(&outsider.encode_to_vec());
    assert!(
        quinn
            .status(&peer::StatusRequest {
                attachment_ref: lead.attachment.attachment_ref.clone(),
                idempotency_key: Some(format!("managed-reply-{request_id}")),
            })
            .await
            .is_err_and(denied)
    );
    assert!(
        quinn
            .status(&peer::StatusRequest {
                attachment_ref: helper.attachment.attachment_ref.clone(),
                idempotency_key: Some(format!("managed-reply-{request_id}")),
            })
            .await
            .is_err_and(denied)
    );
    assert_eq!(
        sage.status(&peer::StatusRequest {
            attachment_ref: helper.attachment.attachment_ref.clone(),
            idempotency_key: Some(format!("managed-reply-{request_id}")),
        })
        .await?
        .message,
        answered.message
    );

    let note = PostToChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: channel_id(),
        expected_revision: Some(4),
        request_id: Some("release-open".into()),
        text: Some(CHANNEL_NOTE.into()),
        mentions: vec!["agent:quinn".into(), "agent:remy".into(), "agent:sage".into()],
        reply_to: None,
    };
    let posted = remy_channels.post_to_channel(&note).await?;
    assert_eq!(remy_channels.post_to_channel(&note).await?, posted);
    let quinn_page = quinn_channels.read_channel(&read_channel()).await?;
    let remy_page = remy_channels.read_channel(&read_channel()).await?;
    let sage_page = sage_channels.read_channel(&read_channel()).await?;
    assert_eq!(quinn_page.posts, remy_page.posts);
    assert_eq!(remy_page.posts, sage_page.posts);
    assert_eq!(quinn_page.posts.len(), 1);
    assert_eq!(quinn_page.posts[0].text.as_deref(), Some(CHANNEL_NOTE));
    assert_eq!(
        quinn_page.posts[0].mentions,
        ["agent:quinn", "agent:remy", "agent:sage"]
    );
    without_private(&quinn_page.encode_to_vec());
    without_private(&remy_page.encode_to_vec());
    without_private(&sage_page.encode_to_vec());

    let activity = operator.activity(&setup, &host).await?;
    without_private(&activity.encode_to_vec());
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(request_id)
            && entry.sender_agent_id.as_deref() == Some("remy")
            && entry.recipient_agent_id.as_deref() == Some("sage")
    }));
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| {
                entry.reply_to.as_deref() == Some(request_id)
                    && entry.sender_agent_id.as_deref() == Some("sage")
                    && entry.recipient_agent_id.as_deref() == Some("remy")
            })
            .count(),
        1
    );

    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
