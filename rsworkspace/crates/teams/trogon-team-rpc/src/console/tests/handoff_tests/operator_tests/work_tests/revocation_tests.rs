use super::super::super::{denied, receive};
use super::*;
use crate::console::constants::CHANNEL;
use trogonai_proto::peers::v1alpha1 as peer;

const PRIVATE: &str = "Review the payment retry after a timeout";
const CHANNEL_NOTE: &str = "reviewer queue is open";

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

fn claim(revision: u64) -> ClaimWorkRequest {
    ClaimWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
        role_id: offer().role_id,
        budget: Some(3),
        expected_revision: Some(revision),
    }
}

#[tokio::test]
async fn removing_remy_denies_connected_collaboration_while_quinn_keeps_access() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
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
    let posted = send(&app, &operator, WORK, "OfferWork", &offer(), StatusCode::OK).await?;
    let offered = OfferWorkResponse::decode_from_slice(&posted)?;
    assert_eq!(offered.work.revision, Some(1));

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let quinn_channels = broker.channels("quinn").await?;
    let remy_channels = broker.channels("remy").await?;
    let quinn_work = broker.work("quinn").await?;
    let remy_work = broker.work("remy").await?;

    let join = |revision| JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: channel_id(),
        expected_revision: Some(revision),
    };
    assert_eq!(quinn_channels.join_channel(&join(1)).await?.revision, Some(2));
    assert_eq!(remy_channels.join_channel(&join(2)).await?.revision, Some(3));

    let note = PostToChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: channel_id(),
        expected_revision: Some(3),
        request_id: Some("queue-open".into()),
        text: Some(CHANNEL_NOTE.into()),
        mentions: vec!["agent:remy".into()],
        reply_to: None,
    };
    let channel_post = remy_channels.post_to_channel(&note).await?;
    assert_eq!(remy_channels.post_to_channel(&note).await?, channel_post);
    let remy_page = remy_channels.read_channel(&read_channel()).await?;
    assert_eq!(remy_page.posts.len(), 1);
    assert_eq!(remy_page.posts[0].text.as_deref(), Some(CHANNEL_NOTE));
    assert_eq!(
        quinn_channels.read_channel(&read_channel()).await?.posts,
        remy_page.posts
    );
    assert_eq!(
        remy_channels.list_channels(&list_channels()).await?.channels[0].joined,
        Some(true)
    );

    let mut private = assignment(&lead, &reviewer, "revoke-1");
    private.text = Some(PRIVATE.into());
    let accepted = quinn.send(&private).await?;
    assert_eq!(quinn.send(&private).await?, accepted);
    host.reconcile(0).await?;
    let prepared = receive(&remy, &reviewer).await?;
    assert_eq!(
        prepared.batch.message_ids,
        [accepted.message.message_id.as_deref().unwrap_or_default()]
    );
    assert_eq!(prepared.messages[0].text.as_deref(), Some(PRIVATE));
    let roster = remy
        .roster(&peer::RosterRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            ..Default::default()
        })
        .await?;
    assert!(roster.peers.iter().any(|peer| peer.peer_id == lead.peer_id));

    for name in ["quinn", "remy"] {
        setup.grant(name).await?;
    }
    let expected = expected_offers(1);
    assert_eq!(quinn_work.list_eligible_work(&list()).await?, expected);
    assert_eq!(remy_work.list_eligible_work(&list()).await?, expected);

    setup.remove_remy().await?;

    assert!(
        remy.send(&assignment(&reviewer, &lead, "revoke-late"))
            .await
            .is_err_and(denied)
    );
    assert!(
        remy.roster(&peer::RosterRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            ..Default::default()
        })
        .await
        .is_err_and(denied)
    );
    assert!(
        remy.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await
        .is_err_and(denied)
    );
    assert!(remy_channels.list_channels(&list_channels()).await.is_err_and(denied));
    assert!(remy_channels.read_channel(&read_channel()).await.is_err_and(denied));
    let late_post = PostToChannelRequest {
        expected_revision: remy_page.revision,
        request_id: Some("queue-late".into()),
        text: Some("late".into()),
        mentions: vec![],
        ..note.clone()
    };
    assert!(remy_channels.post_to_channel(&late_post).await.is_err_and(denied));
    assert!(remy_channels.join_channel(&join(4)).await.is_err_and(denied));
    assert!(remy_work.list_eligible_work(&list()).await.is_err_and(denied));
    assert!(remy_work.claim_work(&claim(1)).await.is_err_and(denied));

    assert!(
        quinn
            .roster(&peer::RosterRequest {
                attachment_ref: lead.attachment.attachment_ref.clone(),
                ..Default::default()
            })
            .await?
            .peers
            .iter()
            .any(|peer| peer.peer_id == lead.peer_id)
    );
    let quinn_batch = quinn
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await?;
    assert!(!quinn_batch.batch.is_set());
    assert_eq!(
        quinn_channels.list_channels(&list_channels()).await?.channels[0].joined,
        Some(true)
    );
    let quinn_page = quinn_channels.read_channel(&read_channel()).await?;
    assert_eq!(quinn_page.posts, remy_page.posts);
    let quinn_note = PostToChannelRequest {
        expected_revision: quinn_page.revision,
        request_id: Some("queue-quinn".into()),
        text: Some("Quinn still posts".into()),
        mentions: vec![],
        ..note
    };
    let quinn_posted = quinn_channels.post_to_channel(&quinn_note).await?;
    assert_eq!(quinn_channels.post_to_channel(&quinn_note).await?, quinn_posted);
    assert_eq!(quinn_work.list_eligible_work(&list()).await?, expected);
    let claimed = quinn_work.claim_work(&claim(1)).await?;
    assert_eq!(claimed.work.holder_id.as_deref(), Some("quinn"));
    assert_eq!(claimed.work.status.as_deref(), Some("claimed"));
    assert!(
        quinn
            .send(&assignment(&lead, &reviewer, "revoke-2"))
            .await
            .is_err_and(denied)
    );

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
