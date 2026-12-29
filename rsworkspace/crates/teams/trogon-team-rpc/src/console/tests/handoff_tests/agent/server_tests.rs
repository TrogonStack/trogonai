//! Packaged team-peer handoff answered by production acp-nats-agent session/prompt handling.

use std::time::Duration;

use anyhow::{Result, anyhow, ensure};
use async_nats::jetstream;
use tokio::{sync::oneshot, time::timeout};

use super::super::operator_tests::invoke;
use super::assignment_text;
use super::server::{SessionServer, on_local_set, reject_unbound_session, reject_wrong_session};
use crate::console::tests::handoff_tests::{Broker, Setup};

#[tokio::test]
#[ignore = "Bazel supplies the packaged team-peer executable"]
async fn packaged_handoff_uses_acp_nats_agent_session_prompt_over_tls() -> Result<()> {
    on_local_set(async {
        let broker = Broker::start().await?;
        let command = |caller| {
            broker
                .peer_process(caller)?
                .ok_or_else(|| anyhow!("missing peer executable"))
        };
        let service = broker.service().await?;
        let setup = Setup::new(jetstream::new(service.clone())).await?;
        let host = setup.host().await?;
        let rpc = host.register(&service).await?;
        setup.js.query_account().await?;

        let reviewer = SessionServer::new("session-remy");
        let lead = SessionServer::new("session-quinn");
        let (ready_reviewer, ready_reviewer_rx) = oneshot::channel();
        let (ready_lead, ready_lead_rx) = oneshot::channel();
        let (stop_reviewer, stop_reviewer_rx) = oneshot::channel();
        let (stop_lead, stop_lead_rx) = oneshot::channel();
        let reviewer_serve = {
            let reviewer = reviewer.clone();
            let nats = broker.service().await?;
            tokio::task::spawn_local(async move {
                reviewer
                    .serve(nats, "checkout_reviewer", ready_reviewer, stop_reviewer_rx)
                    .await
            })
        };
        let lead_serve = {
            let lead = lead.clone();
            let nats = broker.service().await?;
            tokio::task::spawn_local(async move { lead.serve(nats, "checkout_lead", ready_lead, stop_lead_rx).await })
        };
        timeout(Duration::from_secs(15), ready_reviewer_rx).await??;
        timeout(Duration::from_secs(15), ready_lead_rx).await??;

        // Production Session selector: subject session-remy must not accept a body for Quinn.
        reject_wrong_session(
            &broker.service().await?,
            "checkout_reviewer",
            "session-remy",
            "session-quinn",
        )
        .await?;
        ensure!(reviewer.prompts() == 0, "wrong Session must not reach the handler");
        ensure!(reviewer.models() == 0, "wrong Session must not call the model");

        // Session gate: a matching subject/body for Quinn on Remy's prefix is refused.
        reject_unbound_session(&broker.service().await?, "checkout_reviewer", "session-quinn").await?;
        ensure!(reviewer.prompts() == 0, "unbound Session must not reach the handler");
        ensure!(reviewer.models() == 0, "unbound Session must not call the model");

        let mut enroll = command("remy")?;
        enroll.arg("enroll");
        let peer = invoke(enroll, None).await?;
        let task = assignment_text().await?;
        reviewer.expect(task.clone()).await;
        let send = async || -> Result<String> {
            let mut process = command("quinn")?;
            process.args(["send", "--to", &peer, "--request-id", "acp-server-review"]);
            invoke(process, Some(&task)).await
        };
        let id = send().await?;
        assert!(!id.is_empty());
        assert_eq!(send().await?, id);

        let owner = host.clone();
        let scheduler = tokio::task::spawn_local(async move { owner.run().await });
        let mut review = command("remy")?;
        review.args(["run", "--acp-prefix", "checkout_reviewer", "--max-turns", "1"]);
        ensure!(invoke(review, None).await?.is_empty(), "review emitted private output");
        ensure!(reviewer.prompts() == 1, "reviewer ACP server must answer one prompt");
        ensure!(
            reviewer.models() == 1,
            "reviewer model must run once for the bound Session"
        );
        let reply = reviewer.last_reply().await?;

        lead.expect(reply).await;
        let mut lead_worker = command("quinn")?;
        lead_worker.args(["run", "--acp-prefix", "checkout_lead", "--max-turns", "1"]);
        ensure!(
            invoke(lead_worker, None).await?.is_empty(),
            "lead emitted private output"
        );
        ensure!(lead.prompts() == 1, "lead ACP server must answer one prompt");
        ensure!(lead.models() == 1, "lead model must run once for the bound Session");
        lead.last_reply().await?;

        let activity = timeout(Duration::from_secs(15), async {
            loop {
                let activity = setup.activity(&host).await?;
                if activity.entries.len() == 2
                    && activity
                        .entries
                        .iter()
                        .all(|entry| entry.status.as_deref() == Some("acknowledged"))
                {
                    return Ok::<_, anyhow::Error>(activity);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await??;
        assert_eq!(
            activity
                .entries
                .iter()
                .filter(|entry| entry.reply_to.as_deref() == Some(&id))
                .count(),
            1,
            "correlated reply must acknowledge the original handoff"
        );

        let _ = stop_reviewer.send(());
        let _ = stop_lead.send(());
        reviewer_serve
            .await
            .map_err(|error| anyhow!("reviewer server join: {error}"))??;
        lead_serve
            .await
            .map_err(|error| anyhow!("lead server join: {error}"))??;
        scheduler.abort();
        let _ = scheduler.await;
        rpc.stop().await.map_err(|_| anyhow!("stop"))?;
        Ok(())
    })
    .await
}
