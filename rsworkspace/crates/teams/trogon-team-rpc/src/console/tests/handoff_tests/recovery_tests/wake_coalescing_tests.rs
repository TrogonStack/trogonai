//! Observe real poll requests after a recovered batch is acknowledged. A dead
//! worker must not satisfy the assertion that no more prompts are sent.
use super::super::{Broker, Setup, agent, assignment, enrollment, receive};
use acp_nats::{AcpPrefix, AcpSessionId, nats::commands::PromptSubject};
use anyhow::{Result, anyhow, ensure};
use async_nats::jetstream;
use futures::{FutureExt, StreamExt};
use std::{process::Stdio, time::Duration};
use tokio::io::AsyncReadExt;
use trogonai_proto::peers::v1alpha1 as peer;

#[tokio::test]
async fn recovered_pending_batch_prompts_once_across_repeated_polls() -> Result<()> {
    let broker = Broker::start().await?;
    let Some(mut command) = broker.peer_process("remy")? else {
        // Bazel supplies the packaged binary.
        return Ok(());
    };
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "prepare")).await?;
    let accepted = quinn.send(&assignment(&lead, &reviewer, "wake-coalesce-1")).await?;
    let id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow!("handoff"))?;
    host.reconcile(0).await?;
    assert_eq!(receive(&remy, &reviewer).await?.batch.message_ids, [id]);
    remy.detach(&peer::DetachRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
    })
    .await?;
    drop(remy);

    let agent = agent::review_prompt(broker.service().await?, None, None).await?;
    let mut prompts = service
        .subscribe(PromptSubject::new(
            &AcpPrefix::new("checkout_reviewer")?,
            &AcpSessionId::new("session-remy")?,
        ))
        .await?;
    let mut polls = service.subscribe("peer.v1.remy.PeerService.PrepareBatch").await?;
    service.flush().await?;
    let mut child = command
        .args(["run", "--acp-prefix", "checkout_reviewer", "--max-turns", "2"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    tokio::time::timeout(Duration::from_secs(120), async {
        polls.next().await.ok_or_else(|| anyhow!("missing recovery poll"))?;
        prompts.next().await.ok_or_else(|| anyhow!("missing recovery turn"))?;
        agent.await??;
        // The worker is serial. Each subsequent poll proves its predecessor
        // finished, including the original turn and its acknowledgment.
        for _ in 0..3 {
            tokio::select! {
                biased;
                _ = prompts.next() => anyhow::bail!("duplicate recovery turn"),
                status = child.wait() => anyhow::bail!("worker stopped before idle polls: {:?}", status?),
                poll = polls.next() => ensure!(poll.is_some(), "poll subscription closed"),
            }
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let activity = setup.activity(&host).await?;
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| entry.handoff_id.as_deref() == Some(id) && entry.status.as_deref() == Some("acknowledged"))
            .count(),
        1
    );
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| entry.reply_to.as_deref() == Some(id))
            .count(),
        1
    );
    ensure!(child.try_wait()?.is_none(), "worker exited early");
    let mut stdout = child.stdout.take().ok_or_else(|| anyhow!("missing worker stdout"))?;
    child.kill().await?;
    service.flush().await?;
    ensure!(prompts.next().now_or_never().is_none(), "unexpected idle turn");
    let mut output = Vec::new();
    stdout.read_to_end(&mut output).await?;
    ensure!(output.is_empty(), "review emitted output");
    server.stop().await.map_err(|_| anyhow!("stop"))?;
    Ok(())
}
