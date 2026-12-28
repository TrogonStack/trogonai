use super::*;
use futures::StreamExt;
use serde::Deserialize;

use std::time::Duration;

#[derive(Debug, Deserialize, PartialEq)]
struct WorkPage {
    task_id: Option<String>,
    revision: Option<u64>,
    status: Option<String>,
    fencing_token: Option<u64>,
    holder_id: Option<String>,
    correlation_id: Option<String>,
    claim_budget: Option<u64>,
    result_id: Option<String>,
    result_evidence_ref: Option<String>,
}

fn page(output: &Output) -> Result<WorkPage> {
    anyhow::ensure!(output.status.success(), "packaged team-work exited unsuccessfully");
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn complete_args(claim: &WorkPage, result_id: &str, evidence_ref: &str) -> Result<Vec<String>> {
    let task = claim
        .task_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing task"))?;
    let revision = claim.revision.ok_or_else(|| anyhow::anyhow!("missing revision"))?;
    let fencing = claim
        .fencing_token
        .ok_or_else(|| anyhow::anyhow!("missing fencing token"))?;
    let correlation = claim
        .correlation_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing correlation"))?;
    Ok(vec![
        "complete".into(),
        "--task".into(),
        task.into(),
        "--revision".into(),
        revision.to_string(),
        "--fencing-token".into(),
        fencing.to_string(),
        "--result-id".into(),
        result_id.into(),
        "--correlation-id".into(),
        correlation.into(),
        "--evidence-ref".into(),
        evidence_ref.into(),
    ])
}

#[tokio::test]
async fn packaged_claim_next_waits_accepts_and_restricts_completion() -> Result<()> {
    let broker = Broker::start().await?;
    let Some(_) = broker.work_process("remy")? else {
        // Cargo unit tests do not receive the packaged binary. Bazel supplies it.
        return Ok(());
    };
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    let mut scans = service
        .subscribe("peer.v1.remy.TeamWorkService.ListEligibleWork")
        .await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;
    for name in ["quinn", "remy"] {
        broker.rpc(name).await?.enroll(&enrollment(name, "one")).await?;
        setup.grant(name).await?;
    }

    let mut remy = broker
        .work_process("remy")?
        .ok_or_else(|| anyhow::anyhow!("missing packaged team-work"))?;
    remy.args([
        "claim-next",
        "--role",
        "reviewer",
        "--max-budget",
        "3",
        "--wait-seconds",
        "10",
    ]);
    let waiting = run_command(remy, None);
    let publish = async {
        for _ in 0..2 {
            tokio::time::timeout(Duration::from_secs(5), scans.next())
                .await?
                .ok_or_else(|| anyhow::anyhow!("missing discovery request"))?;
        }
        send(&app, &operator, WORK, "OfferWork", &offer(), StatusCode::OK).await
    };
    let (claimed, offered) = tokio::join!(waiting, publish);
    offered?;
    let claimed = page(&claimed?)?;
    assert_eq!(claimed.task_id, offer().task_id);
    assert_eq!(claimed.holder_id.as_deref(), Some("remy"));
    assert_eq!(claimed.status.as_deref(), Some("claimed"));
    assert_eq!(claimed.fencing_token, Some(1));
    assert_eq!(claimed.revision, Some(2));
    assert_eq!(claimed.claim_budget, Some(3));
    assert_eq!(claimed.correlation_id, offer().correlation_id);

    let complete = complete_args(&claimed, "result-1", "output-1")?;
    let mut quinn = broker
        .work_process("quinn")?
        .ok_or_else(|| anyhow::anyhow!("missing packaged team-work"))?;
    quinn.args(&complete);
    anyhow::ensure!(
        !run_command(quinn, None).await?.status.success(),
        "non-holder completed claimed work"
    );

    setup.set_role_grant("remy", "author", &["verify"], 3, 300_000).await?;
    let mut remy = broker
        .work_process("remy")?
        .ok_or_else(|| anyhow::anyhow!("missing packaged team-work"))?;
    remy.args(&complete);
    anyhow::ensure!(
        !run_command(remy, None).await?.status.success(),
        "revoked reviewer completed claimed work"
    );

    setup.grant("remy").await?;
    let mut remy = broker
        .work_process("remy")?
        .ok_or_else(|| anyhow::anyhow!("missing packaged team-work"))?;
    remy.args(complete);
    let finished = page(&run_command(remy, None).await?)?;
    assert_eq!(finished.status.as_deref(), Some("completed"));
    assert_eq!(finished.result_id.as_deref(), Some("result-1"));
    assert_eq!(finished.result_evidence_ref.as_deref(), Some("output-1"));
    assert_eq!(finished.holder_id.as_deref(), Some("remy"));
    assert_eq!(finished.fencing_token, claimed.fencing_token);

    let get = GetWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
    };
    let body = send(&app, &operator, WORK, "GetWork", &get, StatusCode::OK).await?;
    let read = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(read.work.status.as_deref(), Some("completed"));
    assert_eq!(read.work.result_id.as_deref(), Some("result-1"));
    assert_eq!(read.work.result_evidence_ref.as_deref(), Some("output-1"));
    assert_eq!(read.work.result_correlation_id, offer().correlation_id);
    assert_eq!(read.work.holder_id.as_deref(), Some("remy"));

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
