//! Drive the packaged sender against a reviewer discovered after enrollment.

use std::time::Duration;

use anyhow::{Result, ensure};

use super::super::{Broker, Host, peer};

pub(super) async fn send_for_review(broker: &Broker, host: &Host, reviewer: &str, task: &str) -> Result<String> {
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
    .await??;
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
    host.answer_review(&id, "security").await?;
    Ok(id)
}
