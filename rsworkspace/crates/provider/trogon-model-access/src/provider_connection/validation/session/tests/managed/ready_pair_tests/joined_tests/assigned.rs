//! Drive the packaged sender against a reviewer discovered after enrollment.

use std::time::Duration;

use anyhow::{Result, ensure};

use super::super::{Broker, Host, peer};

pub(super) async fn wait_for_reviewer(host: &Host, reviewer: &str) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let activity = host.activity().await?;
            if activity.agents.iter().any(|agent| {
                agent.agent_id.as_deref() == Some(reviewer)
                    && agent.delivery_capability.as_deref() == Some("autonomous_idle_wake")
            }) {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await?
}

pub(super) async fn send_for_review(
    broker: &Broker,
    host: &Host,
    reviewer: &str,
    task: &str,
) -> Result<(String, String)> {
    wait_for_reviewer(host, reviewer).await?;
    let mut discover = broker.peer("quinn");
    discover.arg("discover");
    let roster: serde_json::Value = serde_json::from_str(&peer::invoke(discover, None).await?)?;
    let peers = roster["peers"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("absent roster"))?;
    ensure!(roster["next_page_token"].is_null(), "unexpected second page");
    // The managed host projects the verified Agent ID, not the broker caller.
    let mut matches = peers
        .iter()
        .filter(|p| p["display_name"] == reviewer && p["delivery_capability"] == "autonomous_idle_wake");
    let target = matches
        .next()
        .and_then(|p| p["peer_id"].as_str())
        .ok_or_else(|| anyhow::anyhow!("missing reviewer"))?;
    ensure!(matches.next().is_none(), "ambiguous reviewer");
    let mut send = broker.peer("quinn");
    send.args(["send", "--to", target, "--request-id", "review-installed"]);
    let id = peer::invoke(send, Some(task)).await?;
    ensure!(!id.is_empty(), "missing assignment");
    Ok((id, target.to_owned()))
}

/// A bad correlation must leave the reply available to the correct worker.
pub(super) async fn receive_reply(
    broker: &Broker,
    host: &Host,
    reviewer: &str,
    original: &str,
    expected: String,
) -> Result<()> {
    let command = |request: &str, from: &str| {
        let mut worker = broker.peer("quinn");
        worker.args([
            "await-reply",
            "--acp-prefix",
            "checkout_lead",
            "--from",
            from,
            "--reply-to",
            request,
        ]);
        worker
    };
    let wrong = if original.starts_with('a') { "b" } else { "a" }.repeat(64);
    ensure!(
        peer::invoke(command(&wrong, reviewer), None).await.is_err(),
        "accepted a different request"
    );
    let other = if reviewer.starts_with('b') { "c" } else { "b" }.repeat(64);
    ensure!(
        peer::invoke(command(original, &other), None).await.is_err(),
        "accepted a different reviewer"
    );
    let page = host.activity().await?;
    ensure!(page.entries.len() == 2, "reply loop or missing delivery");
    let reply = page
        .entries
        .iter()
        .find(|entry| entry.reply_to.as_deref() == Some(original))
        .ok_or_else(|| anyhow::anyhow!("missing review reply"))?;
    ensure!(reply.reserved_turns == Some(0) && reply.status.as_deref() != Some("acknowledged"));
    let reply_id = reply
        .handoff_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing reply ID"))?;
    let worker = command(original, reviewer);
    peer::served_turn(
        broker.agent_client("quinn").await,
        "checkout_lead",
        "session-quinn",
        expected,
        async {
            ensure!(peer::invoke(worker, None).await?.is_empty(), "unexpected reply output");
            Ok(())
        },
    )
    .await?;
    Host::verify_receipts(
        async_nats::jetstream::new(broker.service().await),
        reviewer,
        original,
        reply_id,
    )
    .await
}
