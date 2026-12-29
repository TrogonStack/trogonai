mod automatic_offer_tests;
mod bound_offer_tests;
mod caller_binding_tests;
mod capacity_tests;
mod claimed_cancel_tests;
mod claimed_fixture;
mod claimed_freeze_tests;
mod claimed_peer_tests;
mod claimed_recovery_tests;
mod collaboration_tests;
mod deferred_role_tests;
mod delegation_tests;
mod direct_limits_tests;
use team_limits_tests::limited_delegation_host;
mod discovery_pages_tests;
mod handoff_limits_tests;
mod hybrid_review_tests;
mod hybrid_tests;
mod packaged_job_tests;
mod packaged_tests;
mod pipeline_tests;
mod policy_rotation_tests;
mod private_claim_tests;
mod recovery_tests;
mod review_cycle_tests;
mod review_panel_tests;
mod revocation_tests;
mod role_admin_tests;
mod role_delegation_tests;
mod role_readiness_tests;
mod role_send_tests;
mod role_wait_tests;
mod role_worker_tests;
mod team_limits_tests;

use super::super::denied;
use super::*;
use crate::console::constants::{JOB, ROLE, WORK};

async fn send(
    app: &Router,
    operator: &Operator,
    prefix: &str,
    method: &str,
    request: &impl Message,
    status: StatusCode,
) -> Result<Vec<u8>> {
    let path = format!("{prefix}{method}");
    let response = app
        .clone()
        .oneshot(operator.post(&path, request.encode_to_vec())?)
        .await?;
    assert_eq!(response.status(), status, "{method}");
    if status == StatusCode::OK {
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
    Ok(to_bytes(response.into_body(), 65536).await?.to_vec())
}

pub(super) async fn read_role_grant(app: &Router, operator: &Operator, agent: &str) -> Result<GetRoleGrantResponse> {
    let request = GetRoleGrantRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        agent_id: AgentId { value: agent.into() }.into(),
        agent_revision: Some(1),
    };
    let wire = send(app, operator, ROLE, "GetRoleGrant", &request, StatusCode::OK).await?;
    Ok(GetRoleGrantResponse::decode_from_slice(&wire)?)
}

fn offer() -> OfferWorkRequest {
    OfferWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: Some("task-1".into()),
        offer_id: Some("offer-1".into()),
        role_id: Some("reviewer".into()),
        correlation_id: Some("review-1".into()),
        evidence_ref: Some("input-1".into()),
        required_capabilities: vec!["verify".into()],
        budget: Some(3),
    }
}

fn list() -> ListEligibleWorkRequest {
    ListEligibleWorkRequest {
        page_size: None,
        after_task_id: None,
        worker_match: Default::default(),
        project_id: setup::project().into(),
        team_id: setup::team().into(),
    }
}

fn worker_list(budget: u64, private_ready: bool) -> ListEligibleWorkRequest {
    ListEligibleWorkRequest {
        worker_match: trogonai_proto::teams::WorkerMatch {
            role_id: Some("reviewer".into()),
            maximum_budget: Some(budget),
            private_ready: Some(private_ready),
        }
        .into(),
        ..list()
    }
}

fn expected_offers(revision: u64) -> ListEligibleWorkResponse {
    ListEligibleWorkResponse {
        next_after_task_id: None,
        offers: vec![EligibleWork {
            private_only: None,
            private_request_ready: None,
            task_id: Some("task-1".into()),
            revision: Some(revision),
            role_id: Some("reviewer".into()),
            offer_budget: Some(3),
        }],
    }
}

#[tokio::test]
async fn an_operator_offer_has_one_eligible_holder_and_a_correlated_result() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let operator = Operator::new().await?;
    let ordinary = setup.host().await?;
    assert_ne!(operator.activity(&setup, &ordinary).await?.can_manage_work, Some(true));
    send(
        &operator.router(&setup, &ordinary),
        &operator,
        WORK,
        "OfferWork",
        &offer(),
        StatusCode::NOT_FOUND,
    )
    .await?;
    drop(ordinary);
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let app = operator.router(&setup, &host);
    setup
        .roles
        .put(&operator.key, ProjectRole::Member.as_str().into())
        .await?;
    send(&app, &operator, WORK, "OfferWork", &offer(), StatusCode::FORBIDDEN).await?;
    assert_eq!(operator.activity(&setup, &host).await?.can_manage_work, Some(true));
    let posted = send(&app, &operator, WORK, "OfferWork", &offer(), StatusCode::OK).await?;
    let offered = OfferWorkResponse::decode_from_slice(&posted)?;
    assert_eq!(offered.work.status.as_deref(), Some("offered"));
    assert_eq!(offered.work.revision, Some(1));
    assert_eq!(
        send(&app, &operator, WORK, "OfferWork", &offer(), StatusCode::OK).await?,
        posted
    );
    let claim = ClaimWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
        role_id: offer().role_id,
        budget: Some(3),
        expected_revision: offered.work.revision,
    };
    send(&app, &operator, WORK, "ClaimWork", &claim, StatusCode::NOT_FOUND).await?;
    let quinn = broker.work("quinn").await?;
    let remy = broker.work("remy").await?;
    for name in ["remy", "quinn"] {
        broker.rpc(name).await?.enroll(&enrollment(name, "one")).await?;
    }
    assert!(quinn.claim_work(&claim).await.is_err());
    for (capabilities, capacity, ttl) in [("other", 3, 300_000), ("verify", 2, 300_000), ("verify", 3, -1)] {
        setup.set_grant("quinn", &[capabilities], capacity, ttl).await?;
        assert!(quinn.claim_work(&claim).await.is_err());
    }
    setup.grant("quinn").await?;
    setup.grant("remy").await?;
    let (a, b) = tokio::join!(quinn.claim_work(&claim), remy.claim_work(&claim));
    let (winner, loser, who, accepted) = match (a, b) {
        (Ok(a), Err(_)) => (&quinn, &remy, "quinn", a),
        (Err(_), Ok(b)) => (&remy, &quinn, "remy", b),
        _ => anyhow::bail!("expected exactly one claim"),
    };
    assert_eq!(accepted.work.holder_id.as_deref(), Some(who));
    assert_eq!(accepted.work.claim_budget, Some(3));
    assert!(accepted.work.claim_expires_at_ms.is_some_and(|expiry| expiry > 0));
    let result = CompleteWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
        expected_revision: accepted.work.revision,
        fencing_token: accepted.work.fencing_token,
        result_id: Some("result-1".into()),
        correlation_id: offer().correlation_id,
        evidence_ref: Some("output-1".into()),
    };
    assert!(loser.complete_work(&result).await.is_err());
    setup.set_grant(who, &["other"], 3, 300_000).await?;
    assert!(winner.complete_work(&result).await.is_err());
    setup.set_grant(who, &["verify"], 2, 300_000).await?;
    assert!(winner.complete_work(&result).await.is_err());
    setup.grant(who).await?;
    let ack = winner.complete_work(&result).await?;
    assert_eq!(ack.work.status.as_deref(), Some("completed"));
    assert_eq!(winner.complete_work(&result).await?, ack);
    let get = GetWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
    };
    let body = send(&app, &operator, WORK, "GetWork", &get, StatusCode::OK).await?;
    let read = GetWorkResponse::decode_from_slice(&body)?;
    let actors = setup.work_actors().await?;
    assert_eq!(actors.len(), 3);
    assert_eq!(actors[0].0, "person");
    assert_eq!(membership_key_for("shop", &actors[0].1), operator.key);
    assert_eq!(actors[1], ("agent".to_owned(), who.to_owned()));
    assert_eq!(actors[2], actors[1]);
    assert_eq!(read.work.result_id, result.result_id);
    assert_eq!(read.work.result_evidence_ref, result.evidence_ref);
    assert_eq!(read.work.result_correlation_id, result.correlation_id);
    setup.remove_remy().await?;
    assert!(remy.get_work(&get).await.is_err());
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

fn release_job() -> OpenJobRequest {
    OpenJobRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        job_id: Some("release".into()),
        plan: JobPlan {
            request_id: Some("request-1".into()),
            steps: vec![JobStepDef {
                step_id: Some("test".into()),
                assignee_agent_id: Some("remy".into()),
                depends_on: vec![],
            }],
            panels: vec![JobPanelDef {
                panel_id: Some("review".into()),
                required_reviewer_ids: vec!["quinn".into(), "remy".into()],
                quorum: Some(2),
                depends_on: vec![JobDependency {
                    target: Some(JobDependencyTarget::StepId("test".into())),
                }],
            }],
        }
        .into(),
    }
}

#[tokio::test]
async fn an_operator_panel_requires_independent_current_reviewers() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    let jobs = host.register_jobs(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;
    let open = release_job();
    let body = send(&app, &operator, JOB, "OpenJob", &open, StatusCode::OK).await?;
    let opened = OpenJobResponse::decode_from_slice(&body)?;
    assert_eq!(opened.job.panels[0].status.as_deref(), Some("pending"));
    for name in ["remy", "quinn"] {
        broker.rpc(name).await?.enroll(&enrollment(name, "one")).await?;
    }
    let quinn = broker.jobs("quinn").await?;
    let remy = broker.jobs("remy").await?;
    let result = SubmitStepResultRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        job_id: open.job_id.clone(),
        step_id: Some("test".into()),
        result_id: Some("run-1".into()),
        evidence_ref: Some("report-1".into()),
        expected_revision: opened.job.revision,
    };
    assert!(quinn.submit_step_result(&result).await.is_err());
    let done = remy.submit_step_result(&result).await?;
    assert_eq!(done.job.panels[0].status.as_deref(), Some("active"));
    let mut review = SubmitReviewRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        job_id: open.job_id.clone(),
        panel_id: Some("review".into()),
        review_id: Some("opinion-1".into()),
        evidence_ref: Some("report-2".into()),
        expected_revision: done.job.revision,
    };
    let first = quinn.submit_review(&review).await?;
    assert_eq!(first.job.panels[0].reviews.len(), 1);
    assert_eq!(quinn.submit_review(&review).await?, first);
    review.review_id = Some("opinion-2".into());
    review.evidence_ref = Some("report-3".into());
    review.expected_revision = first.job.revision;
    assert!(quinn.submit_review(&review).await.is_err());
    let repeated = SubmitReviewRequest {
        review_id: Some("opinion-1".into()),
        ..review.clone()
    };
    assert!(remy.submit_review(&repeated).await.is_err());
    let second = remy.submit_review(&review).await?;
    assert_eq!(second.job.panels[0].status.as_deref(), Some("satisfied"));
    let get = GetJobRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        job_id: open.job_id,
    };
    let body = send(&app, &operator, JOB, "GetJob", &get, StatusCode::OK).await?;
    assert_eq!(GetJobResponse::decode_from_slice(&body)?.job, second.job);
    setup.remove_remy().await?;
    assert!(remy.get_job(&get).await.is_err());
    jobs.stop().await.map_err(|_| anyhow::anyhow!("stop jobs"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn operator_cancels_a_reassigned_claim_and_neither_holder_can_complete() -> Result<()> {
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
    send(&app, &operator, WORK, "OfferWork", &offer(), StatusCode::OK).await?;
    for name in ["quinn", "remy"] {
        broker.rpc(name).await?.enroll(&enrollment(name, "one")).await?;
        setup.grant(name).await?;
    }
    setup.expired_claim().await?;
    let quinn = broker.work("quinn").await?;
    let remy = broker.work("remy").await?;
    let claim = ClaimWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
        role_id: offer().role_id,
        budget: Some(3),
        expected_revision: Some(2),
    };
    let accepted = quinn.claim_work(&claim).await?;
    assert_eq!(accepted.work.fencing_token, Some(2));
    let mut result = CompleteWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
        expected_revision: accepted.work.revision,
        fencing_token: Some(1),
        result_id: Some("late".into()),
        correlation_id: offer().correlation_id,
        evidence_ref: Some("late-report".into()),
    };
    assert!(remy.complete_work(&result).await.is_err());
    let mut cancel = CancelWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
        expected_revision: accepted.work.revision,
        fencing_token: Some(1),
    };
    send(&app, &operator, WORK, "CancelWork", &cancel, StatusCode::CONFLICT).await?;
    cancel.fencing_token = accepted.work.fencing_token;
    let body = send(&app, &operator, WORK, "CancelWork", &cancel, StatusCode::OK).await?;
    let stopped = CancelWorkResponse::decode_from_slice(&body)?;
    assert_eq!(stopped.work.status.as_deref(), Some("cancelled"));
    result.expected_revision = stopped.work.revision;
    assert!(remy.complete_work(&result).await.is_err());
    result.fencing_token = accepted.work.fencing_token;
    assert!(quinn.complete_work(&result).await.is_err());
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn agents_discover_only_eligible_open_or_expired_work_over_tls() -> Result<()> {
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
    send(&app, &operator, WORK, "OfferWork", &offer(), StatusCode::OK).await?;
    for name in ["quinn", "remy"] {
        broker.rpc(name).await?.enroll(&enrollment(name, "one")).await?;
    }
    let quinn = broker.work("quinn").await?;
    let remy = broker.work("remy").await?;
    assert!(quinn.list_eligible_work(&list()).await.is_err_and(denied));
    // A role cannot grant a skill outside the pinned Agent interface,
    // even when the same grant also includes the skill the offer needs.
    setup
        .set_grant("quinn", &["forged-skill", "verify"], 3, 300_000)
        .await?;
    assert!(quinn.list_eligible_work(&list()).await.is_err_and(denied));
    setup.set_grant("quinn", &["other"], 3, 300_000).await?;
    assert!(quinn.list_eligible_work(&list()).await?.offers.is_empty());
    setup.set_role_grant("quinn", "author", &["verify"], 3, 300_000).await?;
    assert!(quinn.list_eligible_work(&list()).await?.offers.is_empty());
    setup.set_grant("quinn", &["verify"], 2, 300_000).await?;
    assert!(quinn.list_eligible_work(&list()).await?.offers.is_empty());
    for name in ["quinn", "remy"] {
        setup.grant(name).await?;
    }
    let mut foreign = list();
    foreign.team_id = TeamId {
        value: Some("other".into()),
    }
    .into();
    assert!(quinn.list_eligible_work(&foreign).await.is_err_and(denied));
    let mut foreign = list();
    foreign.project_id = ProjectId { value: "other".into() }.into();
    assert!(quinn.list_eligible_work(&foreign).await.is_err_and(denied));
    let expected = expected_offers(1);
    assert_eq!(quinn.list_eligible_work(&list()).await?, expected);
    assert_eq!(remy.list_eligible_work(&list()).await?, expected);
    setup.expired_claim().await?;
    let reclaimable = expected_offers(2);
    assert_eq!(quinn.list_eligible_work(&list()).await?, reclaimable);
    assert_eq!(remy.list_eligible_work(&list()).await?, reclaimable);
    let claim = ClaimWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
        role_id: offer().role_id,
        budget: Some(3),
        expected_revision: Some(2),
    };
    quinn.claim_work(&claim).await?;
    assert!(quinn.list_eligible_work(&list()).await?.offers.is_empty());
    assert!(remy.list_eligible_work(&list()).await?.offers.is_empty());
    setup.remove_remy().await?;
    assert!(remy.list_eligible_work(&list()).await.is_err_and(denied));
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn two_reviewers_claim_distinct_tasks_by_role_without_task_ids() -> Result<()> {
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
    for n in [1, 2] {
        let task = OfferWorkRequest {
            task_id: Some(format!("task-{n}")),
            offer_id: Some(format!("offer-{n}")),
            correlation_id: Some(format!("review-{n}")),
            ..offer()
        };
        send(&app, &operator, WORK, "OfferWork", &task, StatusCode::OK).await?;
    }
    for name in ["quinn", "remy"] {
        broker.rpc(name).await?.enroll(&enrollment(name, "one")).await?;
        setup.grant(name).await?;
    }
    let quinn = broker.work("quinn").await?;
    let remy = broker.work("remy").await?;
    let take = |client, limit| {
        trogon_team_rpc::claim_next_for_role(client, setup::project(), setup::team(), "reviewer", limit)
    };
    assert!(take(&quinn, 2).await?.is_none());
    let (left, right) = tokio::join!(take(&quinn, 3), take(&remy, 3));
    let left = left?.ok_or_else(|| anyhow::anyhow!("missing Quinn claim"))?;
    let right = right?.ok_or_else(|| anyhow::anyhow!("missing Remy claim"))?;
    assert_ne!(left.task_id, right.task_id);
    for (name, claim) in [("quinn", left), ("remy", right)] {
        assert_eq!(claim.holder_id.as_deref(), Some(name));
        assert_eq!(claim.claim_budget, Some(3));
        assert_eq!(claim.fencing_token, Some(1));
        assert_eq!(claim.revision, Some(2));
    }
    assert!(take(&remy, 3).await?.is_none());
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
