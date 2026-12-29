mod agent;
mod broker;
pub(super) mod issuer;
mod operator_tests;
mod recovery_tests;
mod roster_pages_tests;
mod send_vault_tests;
mod setup;
mod watch_tests;

use std::{num::NonZeroU32, time::Duration};

use anyhow::{Result, ensure};
use async_nats::jetstream;
use trogon_peer_nats::{PeerRpcClient, PeerRpcClientError};
use trogon_team_rpc::run_attached;
use trogonai_proto::peers::v1alpha1 as peer;

use self::{broker::Broker, setup::Setup};

fn enrollment(name: &str, connector: &str) -> peer::EnrollRequest {
    peer::EnrollRequest {
        installation_id: Some(format!("installation-{name}")),
        native_session_id: Some(format!("session-{name}")),
        connector_id: Some(connector.into()),
        collaboration_ref: Some("checkout".into()),
        display_name: Some(name.into()),
    }
}

fn assignment(from: &peer::EnrollResponse, to: &peer::EnrollResponse, key: &str) -> peer::SendRequest {
    peer::SendRequest {
        attachment_ref: from.attachment.attachment_ref.clone(),
        recipient_peer_id: to.peer_id.clone(),
        idempotency_key: Some(key.into()),
        text: Some("Review the payment retry after a timeout".into()),
        ..Default::default()
    }
}

async fn fail_one_turn(
    remy: &trogon_peer_nats::PeerRpcClient,
    attachment: &peer::AttachmentRef,
    handoff_id: &str,
) -> Result<()> {
    let mut calls = 0;
    let worker = run_attached(remy, attachment, NonZeroU32::MIN, async |id, _| {
        ensure!(id == handoff_id, "unexpected recovered assignment");
        calls += 1;
        anyhow::bail!("simulated ACP turn failure")
    });
    let Err(err) = tokio::time::timeout(Duration::from_secs(10), worker).await? else {
        anyhow::bail!("failed ACP turn must stop the worker");
    };
    ensure!(
        !err.to_string().contains("turn budget exhausted"),
        "budget spent before three failed turns"
    );
    ensure!(calls == 1, "prompt must run exactly once per failed attempt");
    Ok(())
}

fn denied(error: PeerRpcClientError) -> bool {
    matches!(error, PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault)) if fault.status().code == 7)
}

async fn receive(client: &PeerRpcClient, enrollment: &peer::EnrollResponse) -> Result<peer::PrepareBatchResponse> {
    let request = peer::PrepareBatchRequest {
        attachment_ref: enrollment.attachment.attachment_ref.clone(),
        prompt_id: None,
        expected_request_id: None,
        reserve_turn_for: None,
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut ticks = tokio::time::interval(Duration::from_millis(150));
        loop {
            ticks.tick().await;
            let batch = client.prepare_batch(&request).await?;
            if batch.batch.is_set() {
                return Ok(batch);
            }
        }
    })
    .await?
}

#[tokio::test]
async fn offline_handoff_recovers_over_tls_and_revocation_denies_new_work() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let js = jetstream::new(service.clone());
    let setup = Setup::new(js.clone()).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    js.query_account().await?;
    let operator = operator_tests::Operator::new().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    assert!(quinn.enroll(&enrollment("remy", "one")).await.is_err_and(denied));
    let mut lead_request = enrollment("quinn", "one");
    lead_request.display_name = Some("remy".into());
    let lead = quinn.enroll(&lead_request).await?;
    let offline = remy.enroll(&enrollment("remy", "one")).await?;
    let roster = remy
        .roster(&peer::RosterRequest {
            attachment_ref: offline.attachment.attachment_ref.clone(),
            ..Default::default()
        })
        .await?;
    assert!(
        roster
            .peers
            .iter()
            .any(|p| p.peer_id == lead.peer_id && p.display_name.as_deref() == Some("quinn"))
    );
    remy.detach(&peer::DetachRequest {
        attachment_ref: offline.attachment.attachment_ref.clone(),
    })
    .await?;
    drop(remy);
    let work = assignment(&lead, &offline, "checkout-1");
    let accepted = quinn.send(&work).await?;
    assert_eq!(quinn.send(&work).await?, accepted);
    quinn
        .detach(&peer::DetachRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
        })
        .await?;
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    drop(host);
    service.drain().await?;

    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&replacement).await?;
    setup.js.query_account().await?;
    let remy = broker.rpc("remy").await?;
    let current = remy.enroll(&enrollment("remy", "two")).await?;
    assert_eq!(offline.peer_id, current.peer_id);
    assert_ne!(offline.attachment.attachment_ref, current.attachment.attachment_ref);
    assert!(
        remy.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: offline.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await
        .is_err()
    );
    let owner = host.clone();
    let scheduler = tokio::spawn(async move { owner.run().await });
    remy.detach(&peer::DetachRequest {
        attachment_ref: current.attachment.attachment_ref.clone(),
    })
    .await?;
    let agent;
    if let Some(mut command) = broker.peer_process("remy")? {
        command.args(["run", "--acp-prefix", "checkout_reviewer", "--max-turns", "1"]);
        let message_id = accepted
            .message
            .message_id
            .clone()
            .ok_or_else(|| anyhow::anyhow!("missing message ID"))?;
        let sandbox = agent::interrupt_worker(broker.service().await?, &mut command, &message_id).await?;
        let pending = operator.activity(&setup, &host).await?;
        assert_eq!(pending.entries.len(), 1);
        assert_eq!(pending.entries[0].handoff_id, accepted.message.message_id);
        assert_eq!(pending.entries[0].status.as_deref(), Some("prepared"));
        let expiry = pending
            .agents
            .iter()
            .find(|member| member.agent_id.as_deref() == Some("remy"))
            .and_then(|member| member.expires_at_ms)
            .ok_or_else(|| anyhow::anyhow!("missing crashed worker lease"))?;
        let remaining = expiry.saturating_sub(chrono::Utc::now().timestamp_millis());
        anyhow::ensure!((1..=10_000).contains(&remaining), "unexpected worker lease");
        tokio::time::sleep(Duration::from_millis(u64::try_from(remaining)? + 20)).await;
        agent = agent::review_prompt(
            broker.service().await?,
            Some(agent::EffectRetry { message_id, sandbox }),
            None,
        )
        .await?;
        let status = tokio::time::timeout(Duration::from_secs(115), command.status()).await??;
        anyhow::ensure!(status.success(), "replacement worker failed: {status}");
        let activity = operator.activity(&setup, &host).await?;
        assert!(activity.agents.iter().any(|member| {
            member.agent_id.as_deref() == Some("remy") && member.availability.as_deref() == Some("offline")
        }));
    } else {
        let current = remy.enroll(&enrollment("remy", "three")).await?;
        agent = agent::review_prompt(broker.service().await?, None, None).await?;
        let mut turn =
            trogon_team_rpc::AcpTurn::connect(broker.reviewer().await?, "checkout_reviewer", "session-remy").await?;
        let worker = trogon_team_rpc::run_attached(
            &remy,
            &current.attachment.attachment_ref,
            std::num::NonZeroU32::MIN,
            async |id, prompt| turn.prompt(id, prompt).await,
        );
        tokio::time::timeout(Duration::from_secs(115), worker).await??;
        remy.detach(&peer::DetachRequest {
            attachment_ref: current.attachment.attachment_ref.clone(),
        })
        .await?;
    }
    // Quinn can reconnect after detaching once the assignment was accepted.
    let lead = quinn.enroll(&enrollment("quinn", "two")).await?;
    let replies = receive(&quinn, &lead).await?;
    let expected = agent.await??;
    assert_eq!(replies.messages.len(), 1);
    assert_eq!(replies.messages[0].metadata.sender_peer_id, current.peer_id);
    assert_eq!(replies.messages[0].text.as_deref(), Some(expected.as_str()));
    assert_eq!(
        replies.messages[0].metadata.reply_to_message_id,
        accepted.message.message_id
    );
    let activity = operator.activity(&setup, &host).await?;
    assert_eq!(activity.entries.len(), 2);
    assert!(
        activity
            .entries
            .iter()
            .any(|e| e.reply_to == accepted.message.message_id
                && e.sender_agent_id.as_deref() == Some("remy")
                && e.recipient_agent_id.as_deref() == Some("quinn"))
    );
    assert!(
        activity
            .entries
            .iter()
            .any(|e| e.handoff_id == accepted.message.message_id && e.status.as_deref() == Some("acknowledged"))
    );
    let current = remy.enroll(&enrollment("remy", "status")).await?;
    assert_eq!(current.peer_id, offline.peer_id);
    let saved_reply = peer::StatusRequest {
        attachment_ref: current.attachment.attachment_ref.clone(),
        idempotency_key: Some(format!(
            "managed-reply-{}",
            accepted.message.message_id.as_deref().unwrap_or_default()
        )),
    };
    assert_eq!(remy.status(&saved_reply).await?.message, replies.messages[0].metadata);
    setup.remove_remy().await?;
    assert!(operator.activity(&setup, &host).await?.entries.is_empty());
    assert!(
        quinn
            .send(&assignment(&lead, &offline, "checkout-2"))
            .await
            .is_err_and(denied)
    );
    assert!(
        quinn
            .prepare_batch(&peer::PrepareBatchRequest {
                attachment_ref: lead.attachment.attachment_ref.clone(),
                prompt_id: None,
                expected_request_id: None,
                reserve_turn_for: None,
            })
            .await
            .is_err_and(denied)
    );
    assert!(remy.status(&saved_reply).await.is_err_and(denied));
    scheduler.abort();
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
