use super::*;

fn job_id() -> Option<String> {
    Some("pipeline".into())
}

fn plan() -> JobPlan {
    let assigned = |id: &str, agent: &str, prerequisites: &[&str]| JobStepDef {
        step_id: Some(id.into()),
        assignee_agent_id: Some(agent.into()),
        depends_on: prerequisites
            .iter()
            .map(|step| JobDependency {
                target: Some(JobDependencyTarget::StepId((*step).into())),
            })
            .collect(),
    };
    JobPlan {
        request_id: Some("request-pipeline".into()),
        steps: vec![
            assigned("research", "quinn", &[]),
            assigned("implementation", "remy", &["research"]),
            assigned("test-plan", "quinn", &["research"]),
            assigned("verification", "sage", &["implementation", "test-plan"]),
        ],
        panels: vec![],
    }
}

fn open() -> OpenJobRequest {
    OpenJobRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        job_id: job_id(),
        plan: plan().into(),
    }
}

fn get() -> GetJobRequest {
    GetJobRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        job_id: job_id(),
    }
}

fn result(step_id: &str, result_id: &str, evidence_ref: &str, revision: Option<u64>) -> SubmitStepResultRequest {
    SubmitStepResultRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        job_id: job_id(),
        step_id: Some(step_id.into()),
        result_id: Some(result_id.into()),
        evidence_ref: Some(evidence_ref.into()),
        expected_revision: revision,
    }
}

fn step<'a>(job: &'a JobView, id: &str) -> Result<&'a JobStepView> {
    job.steps
        .iter()
        .find(|step| step.step_id.as_deref() == Some(id))
        .ok_or_else(|| anyhow::anyhow!("missing step {id}"))
}

#[tokio::test]
async fn three_agent_pipeline_holds_verification_until_parallel_prerequisites_and_survives_exact_retry() -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_sage(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    let jobs = host.register_jobs(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;

    let body = send(&app, &operator, JOB, "OpenJob", &open(), StatusCode::OK).await?;
    let opened = OpenJobResponse::decode_from_slice(&body)?;
    assert_eq!(
        send(&app, &operator, JOB, "OpenJob", &open(), StatusCode::OK).await?,
        body
    );
    assert_eq!(opened.job.status.as_deref(), Some("open"));
    assert_eq!(step(&opened.job, "research")?.status.as_deref(), Some("active"));
    assert_eq!(step(&opened.job, "implementation")?.status.as_deref(), Some("pending"));
    assert_eq!(step(&opened.job, "verification")?.status.as_deref(), Some("pending"));

    for name in ["quinn", "remy", "sage"] {
        broker.rpc(name).await?.enroll(&enrollment(name, "one")).await?;
    }
    let quinn = broker.jobs("quinn").await?;
    let remy = broker.jobs("remy").await?;
    let sage = broker.jobs("sage").await?;

    let premature = result("verification", "verify-early", "ev-early", opened.job.revision);
    assert!(sage.submit_step_result(&premature).await.is_err());
    assert!(remy.submit_step_result(&premature).await.is_err_and(denied));
    assert!(
        remy.submit_step_result(&result(
            "research",
            "research-foreign",
            "ev-foreign",
            opened.job.revision
        ))
        .await
        .is_err_and(denied)
    );

    let researched = quinn
        .submit_step_result(&result("research", "research-1", "ev-research", opened.job.revision))
        .await?;
    assert_eq!(step(&researched.job, "research")?.status.as_deref(), Some("completed"));
    assert_eq!(
        step(&researched.job, "research")?.result_id.as_deref(),
        Some("research-1")
    );
    assert_eq!(
        step(&researched.job, "implementation")?.status.as_deref(),
        Some("active")
    );
    assert_eq!(
        step(&researched.job, "verification")?.status.as_deref(),
        Some("pending")
    );
    assert_eq!(
        quinn
            .submit_step_result(&result(
                "research",
                "research-1",
                "ev-research",
                researched.job.revision,
            ))
            .await?,
        researched
    );
    assert_eq!(step(&researched.job, "test-plan")?.status.as_deref(), Some("active"));
    let prepared = quinn
        .submit_step_result(&result("test-plan", "cases-1", "ev-plan", researched.job.revision))
        .await?;
    assert_eq!(step(&prepared.job, "verification")?.status.as_deref(), Some("pending"));
    assert!(
        sage.submit_step_result(&result("verification", "verify-half", "ev-half", prepared.job.revision,))
            .await
            .is_err()
    );

    let implemented = remy
        .submit_step_result(&result(
            "implementation",
            "implementation-1",
            "ev-implementation",
            prepared.job.revision,
        ))
        .await?;
    assert_eq!(
        step(&implemented.job, "implementation")?.status.as_deref(),
        Some("completed")
    );
    assert_eq!(
        step(&implemented.job, "implementation")?.result_id.as_deref(),
        Some("implementation-1")
    );
    assert_eq!(
        step(&implemented.job, "verification")?.status.as_deref(),
        Some("active")
    );
    let after_activation = implemented.job.revision;
    assert_eq!(after_activation, prepared.job.revision.map(|revision| revision + 2));

    jobs.stop().await.map_err(|_| anyhow::anyhow!("stop jobs"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    drop(app);
    drop(host);

    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    let jobs = host.register_jobs(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;
    for name in ["quinn", "remy", "sage"] {
        broker.rpc(name).await?.enroll(&enrollment(name, "one")).await?;
    }
    let quinn = broker.jobs("quinn").await?;
    let remy = broker.jobs("remy").await?;
    let sage = broker.jobs("sage").await?;

    let replayed = remy
        .submit_step_result(&result(
            "implementation",
            "implementation-1",
            "ev-implementation",
            prepared.job.revision,
        ))
        .await?;
    assert_eq!(replayed, implemented);
    assert_eq!(step(&replayed.job, "verification")?.status.as_deref(), Some("active"));
    assert_eq!(
        remy.submit_step_result(&result(
            "implementation",
            "implementation-1",
            "ev-implementation",
            after_activation,
        ))
        .await?,
        replayed
    );
    assert!(
        remy.submit_step_result(&result(
            "implementation",
            "implementation-other",
            "ev-other",
            after_activation,
        ))
        .await
        .is_err()
    );

    let verified = sage
        .submit_step_result(&result(
            "verification",
            "verification-1",
            "ev-verification",
            after_activation,
        ))
        .await?;
    assert_eq!(
        step(&verified.job, "verification")?.status.as_deref(),
        Some("completed")
    );
    assert_eq!(
        step(&verified.job, "verification")?.result_id.as_deref(),
        Some("verification-1")
    );
    assert_eq!(
        step(&verified.job, "verification")?.evidence_ref.as_deref(),
        Some("ev-verification")
    );
    assert_eq!(
        sage.submit_step_result(&result(
            "verification",
            "verification-1",
            "ev-verification",
            verified.job.revision,
        ))
        .await?,
        verified
    );

    let body = send(&app, &operator, JOB, "GetJob", &get(), StatusCode::OK).await?;
    let signed = GetJobResponse::decode_from_slice(&body)?;
    assert_eq!(signed.job.status.as_deref(), Some("completed"));
    assert_eq!(signed.job, verified.job);
    let reopened = send(&app, &operator, JOB, "OpenJob", &open(), StatusCode::OK).await?;
    assert_eq!(OpenJobResponse::decode_from_slice(&reopened)?.job, verified.job);
    let cancel = CancelJobRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        job_id: job_id(),
        expected_revision: signed.job.revision,
    };
    send(&app, &operator, JOB, "CancelJob", &cancel, StatusCode::CONFLICT).await?;
    assert_eq!(sage.get_job(&get()).await?.job, verified.job);
    assert_eq!(quinn.get_job(&get()).await?.job, verified.job);

    let mut foreign = get();
    foreign.team_id = TeamId {
        value: Some("other".into()),
    }
    .into();
    assert!(sage.get_job(&foreign).await.is_err_and(denied));
    jobs.stop().await.map_err(|_| anyhow::anyhow!("stop jobs"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
