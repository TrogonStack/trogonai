use super::*;
use crate::console::constants::CHANNEL;

const EVIDENCE: &str = "release-evidence-1";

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

fn missing_reviewers(panel: &JobPanelView) -> Vec<&str> {
    panel
        .required_reviewer_ids
        .iter()
        .map(String::as_str)
        .filter(|id| {
            !panel
                .reviews
                .iter()
                .any(|review| review.reviewer_id.as_deref() == Some(id))
        })
        .collect()
}

#[tokio::test]
async fn a_live_channel_review_panel_keeps_reviewer_identities_separate() -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_sage(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    let jobs = host.register_jobs(&service).await?;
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
    let join = |revision| JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: channel_id(),
        expected_revision: Some(revision),
    };
    send(&app, &operator, CHANNEL, "JoinChannel", &join(1), StatusCode::OK).await?;

    for name in ["quinn", "remy", "sage"] {
        broker.rpc(name).await?.enroll(&enrollment(name, "one")).await?;
    }
    let quinn_channels = broker.channels("quinn").await?;
    let remy_channels = broker.channels("remy").await?;
    let sage_channels = broker.channels("sage").await?;
    assert_eq!(quinn_channels.join_channel(&join(2)).await?.revision, Some(3));
    assert_eq!(remy_channels.join_channel(&join(3)).await?.revision, Some(4));
    assert_eq!(sage_channels.join_channel(&join(4)).await?.revision, Some(5));

    let open = release_job();
    let body = send(&app, &operator, JOB, "OpenJob", &open, StatusCode::OK).await?;
    let opened = OpenJobResponse::decode_from_slice(&body)?;
    assert_eq!(opened.job.panels[0].status.as_deref(), Some("pending"));

    let evidence = PostToChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: channel_id(),
        expected_revision: Some(5),
        request_id: Some("evidence-1".into()),
        text: Some(EVIDENCE.into()),
        mentions: vec!["agent:quinn".into(), "agent:remy".into()],
        reply_to: None,
    };
    let posted = send(&app, &operator, CHANNEL, "PostToChannel", &evidence, StatusCode::OK).await?;
    assert_eq!(
        send(&app, &operator, CHANNEL, "PostToChannel", &evidence, StatusCode::OK).await?,
        posted
    );
    let receipt = PostToChannelResponse::decode_from_slice(&posted)?;
    let quinn_page = quinn_channels.read_channel(&read_channel()).await?;
    let remy_page = remy_channels.read_channel(&read_channel()).await?;
    assert_eq!(quinn_page.revision, remy_page.revision);
    assert_eq!(quinn_page.posts, remy_page.posts);
    assert_eq!(quinn_page.posts.len(), 1);
    assert_eq!(quinn_page.posts[0].message_id, receipt.message_id);
    assert_eq!(quinn_page.posts[0].text.as_deref(), Some(EVIDENCE));
    assert_eq!(
        sage_channels.read_channel(&read_channel()).await?.posts,
        quinn_page.posts
    );

    let remy = broker.jobs("remy").await?;
    let quinn = broker.jobs("quinn").await?;
    let sage = broker.jobs("sage").await?;
    let result = SubmitStepResultRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        job_id: open.job_id.clone(),
        step_id: Some("test".into()),
        result_id: Some("run-1".into()),
        evidence_ref: Some(EVIDENCE.into()),
        expected_revision: opened.job.revision,
    };
    let done = remy.submit_step_result(&result).await?;
    assert_eq!(done.job.panels[0].status.as_deref(), Some("active"));
    assert_eq!(remy.submit_step_result(&result).await?, done);

    let mut review = SubmitReviewRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        job_id: open.job_id.clone(),
        panel_id: Some("review".into()),
        review_id: Some("opinion-1".into()),
        evidence_ref: Some(EVIDENCE.into()),
        expected_revision: done.job.revision,
    };
    assert!(sage.submit_review(&review).await.is_err_and(denied));

    let first = quinn.submit_review(&review).await?;
    assert_eq!(first.job.status.as_deref(), Some("open"));
    assert_eq!(first.job.panels[0].status.as_deref(), Some("active"));
    assert_eq!(first.job.panels[0].reviews.len(), 1);
    assert_eq!(first.job.panels[0].reviews[0].reviewer_id.as_deref(), Some("quinn"));
    assert_eq!(missing_reviewers(&first.job.panels[0]), ["remy"]);
    assert_eq!(quinn.submit_review(&review).await?, first);

    review.review_id = Some("opinion-2".into());
    review.expected_revision = first.job.revision;
    assert!(quinn.submit_review(&review).await.is_err());
    let repeated = SubmitReviewRequest {
        review_id: Some("opinion-1".into()),
        ..review.clone()
    };
    assert!(remy.submit_review(&repeated).await.is_err());

    let second = remy.submit_review(&review).await?;
    assert_eq!(second.job.panels[0].status.as_deref(), Some("satisfied"));
    assert_eq!(second.job.panels[0].reviews.len(), 2);
    assert!(missing_reviewers(&second.job.panels[0]).is_empty());
    assert_eq!(remy.submit_review(&review).await?, second);

    let get = GetJobRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        job_id: open.job_id,
    };
    let body = send(&app, &operator, JOB, "GetJob", &get, StatusCode::OK).await?;
    let read = GetJobResponse::decode_from_slice(&body)?;
    assert_eq!(read.job, second.job);
    assert_eq!(read.job.status.as_deref(), Some("completed"));
    assert_eq!(read.job.panels[0].status.as_deref(), Some("satisfied"));
    assert_eq!(read.job.panels[0].reviews.len(), 2);

    jobs.stop().await.map_err(|_| anyhow::anyhow!("stop jobs"))?;
    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
