use super::super::agent;
use super::*;
use anyhow::{anyhow, ensure};
use std::time::Duration;
use tokio::{process::Command, time::timeout};

pub(in super::super) async fn invoke(command: Command, input: Option<&str>) -> Result<String> {
    let output = run_command(command, input).await?;
    ensure!(output.status.success(), "peer command failed: {}", output.status);
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

#[tokio::test]
async fn packaged_agents_finish_one_operator_released_assignment() -> Result<()> {
    let broker = Broker::start().await?;
    let Some(mut enroll) = broker.peer_process("remy")? else {
        return Ok(());
    };
    let command = |caller| {
        broker
            .peer_process(caller)?
            .ok_or_else(|| anyhow!("missing peer executable"))
    };
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let limits = setup.provision_work_limits().await?;
    let deadline = u64::try_from(chrono::Utc::now().timestamp_millis() + 600_000)?;
    let ceilings = trogon_team_nats::WorkCeilings {
        team_units: 10,
        team_claims: 3,
        cumulative_units: 100,
        delegations_per_agent: 1,
    };
    let revision = limits
        .publish_with_handoff_limit("checkout", ceilings, 1, 1, deadline, 0)
        .await?;
    let host = setup.handoff_host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let task = agent::assignment_text().await?;
    enroll.arg("enroll");
    let reviewer = invoke(enroll, None).await?;
    let send = async || -> Result<String> {
        let mut process = command("quinn")?;
        process.args(["send", "--to", &reviewer, "--request-id", "payment-review"]);
        invoke(process, Some(&task)).await
    };
    let id = send().await?;
    assert!(!id.is_empty());
    assert_eq!(send().await?, id);
    let activity = operator.activity(&setup, &host).await?;
    assert_eq!(activity.entries.len(), 1);
    assert_eq!(activity.entries[0].handoff_id.as_deref(), Some(id.as_str()));
    let control = async |action: &str, revision| -> Result<()> {
        let request = ControlHandoffRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            handoff_id: Some(id.clone()),
            expected_revision: Some(revision),
            action: Some(action.to_owned()),
            reason: Some("Check review scope".into()),
            request_id: Some(format!("control-{action}")),
        };
        let response = operator
            .router(&setup, &host)
            .oneshot(operator.post(CONTROL, request.encode_to_vec())?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        Ok(())
    };
    control("pause", 1).await?;
    // The operator can freeze new work without stranding a prepared reply.
    let frozen = limits
        .publish_with_handoff_limit("checkout", ceilings, 0, 0, deadline, revision)
        .await?;
    assert_eq!(send().await?, id);
    let owner = host.clone();
    let scheduler = tokio::spawn(async move { owner.run().await });
    let mut review = command("remy")?;
    review.args(["run", "--acp-prefix", "checkout_reviewer", "--max-turns", "1"]);
    let reviewed = agent::responder(broker.service().await?, "checkout_reviewer", "session-remy", task).await?;
    let worker = tokio::spawn(invoke(review, None));
    timeout(Duration::from_secs(10), async {
        loop {
            let activity = setup.activity(&host).await?;
            assert_eq!(activity.entries.len(), 1);
            assert_eq!(activity.entries[0].status.as_deref(), Some("paused"));
            if activity.agents.iter().any(|member| {
                member.agent_id.as_deref() == Some("remy")
                    && member.delivery_capability.as_deref() == Some("autonomous_idle_wake")
            }) {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await??;
    assert!(!reviewed.is_finished());
    control("resume", 2).await?;
    // A busy heartbeat after preparation proves the worker survived the refusal.
    timeout(Duration::from_secs(15), async {
        loop {
            let activity = setup.activity(&host).await?;
            let entry = &activity.entries[0];
            assert_eq!(entry.handoff_id.as_deref(), Some(id.as_str()));
            assert_eq!(entry.reserved_turns, Some(0));
            if entry.status.as_deref() == Some("prepared")
                && activity.agents.iter().any(|member| {
                    member.agent_id.as_deref() == Some("remy") && member.availability.as_deref() == Some("busy")
                })
            {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await??;
    assert!(!reviewed.is_finished());
    assert!(!worker.is_finished());
    limits
        .publish_with_handoff_limit("checkout", ceilings, 0, 1, deadline, frozen)
        .await?;
    ensure!(worker.await??.is_empty(), "review emitted private output");
    let reply = reviewed.await??;
    let received = agent::responder(broker.service().await?, "checkout_lead", "session-quinn", reply).await?;
    let mut lead = command("quinn")?;
    lead.args(["run", "--acp-prefix", "checkout_lead", "--max-turns", "1"]);
    ensure!(invoke(lead, None).await?.is_empty(), "lead emitted private output");
    received.await??;
    let activity = operator.activity(&setup, &host).await?;
    assert_eq!(activity.entries.len(), 2);
    assert!(
        activity
            .entries
            .iter()
            .all(|e| e.status.as_deref() == Some("acknowledged"))
    );
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|e| e.reply_to.as_deref() == Some(&id))
            .count(),
        1
    );
    assert_eq!(activity.agents.len(), 2);
    assert!(
        activity
            .agents
            .iter()
            .all(|a| a.availability.as_deref() == Some("offline"))
    );
    scheduler.abort();
    server.stop().await.map_err(|_| anyhow!("stop"))?;
    Ok(())
}
