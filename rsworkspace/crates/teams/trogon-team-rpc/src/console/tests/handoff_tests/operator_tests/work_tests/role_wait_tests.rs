use super::super::super::{denied, receive};
use super::claimed_fixture::PRIVATE;
use super::*;
use anyhow::ensure;
use futures::{FutureExt, StreamExt};
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, time::timeout};
use trogonai_proto::peers::v1alpha1 as peer;

fn without_private(body: &[u8]) {
    assert!(!String::from_utf8_lossy(body).contains(PRIVATE));
}

fn ready_role(attachment: &peer::EnrollResponse, role: &str, budget: u64) -> peer::HeartbeatRequest {
    peer::HeartbeatRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_READY.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER.into()),
        private_role_id: Some(role.into()),
        private_max_budget: Some(budget),
        ..Default::default()
    }
}

fn send_args(request_id: &str, wait_flag: &str) -> Vec<String> {
    vec![
        "send".into(),
        "--role".into(),
        "reviewer".into(),
        "--budget".into(),
        "3".into(),
        "--require-capability".into(),
        "verify".into(),
        "--request-id".into(),
        request_id.into(),
        wait_flag.into(),
        "15".into(),
    ]
}

async fn invoke_send(broker: &Broker, request_id: &str, wait_flag: &str) -> Result<String> {
    let mut sender = broker
        .peer_process("quinn")?
        .ok_or_else(|| anyhow::anyhow!("missing sender"))?;
    sender.args(send_args(request_id, wait_flag));
    super::super::packaged_tests::invoke(sender, Some(PRIVATE)).await
}

#[tokio::test]
async fn packaged_role_send_waits_for_a_late_private_worker_over_tls() -> Result<()> {
    verify_late_worker("--wait-for-worker-seconds").await
}

#[tokio::test]
async fn packaged_sender_polls_a_durable_request_until_reconciliation_over_tls() -> Result<()> {
    verify_late_worker("--queue-for-seconds").await
}

async fn verify_late_worker(wait_flag: &str) -> Result<()> {
    let broker = Broker::with_sage().await?;
    let Some(mut sender) = broker.peer_process("quinn")? else {
        // Cargo unit tests do not receive the packaged binary. Bazel supplies it.
        return Ok(());
    };
    let service = broker.service().await?;
    let setup = Setup::with_sage(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    let mut renewals = service.subscribe("peer.v1.quinn.PeerService.Heartbeat").await?;
    let mut sends = service.subscribe("peer.v1.quinn.PeerService.Send").await?;
    let mut lookups = service.subscribe("peer.v1.quinn.PeerService.Status").await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;

    let remy = broker.rpc("remy").await?;
    let sage = broker.rpc("sage").await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let helper = sage.enroll(&enrollment("sage", "one")).await?;
    setup.grant("remy").await?;

    sender
        .args(send_args("role-wait-1", wait_flag))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut waiting = sender.spawn()?;
    let mut stdin = waiting
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing sender stdin"))?;
    stdin.write_all(PRIVATE.as_bytes()).await?;
    drop(stdin);

    let waiting = async {
        let output = timeout(Duration::from_secs(20), waiting.wait_with_output()).await??;
        ensure!(output.status.success(), "waiting sender failed: {}", output.status);
        without_private(&output.stdout);
        without_private(&output.stderr);
        let request_id = String::from_utf8(output.stdout)?.trim_end().to_owned();
        ensure!(!request_id.is_empty(), "missing accepted message id");
        Ok::<_, anyhow::Error>(request_id)
    };
    let advertise = async {
        // The private body is sent once after durable admission. Ordinary
        // selection misses still require another send with the same terms.
        let durable = wait_flag == "--queue-for-seconds";
        for _ in 0..if durable { 1 } else { 5 } {
            timeout(Duration::from_secs(5), sends.next())
                .await?
                .ok_or_else(|| anyhow::anyhow!("missing role send attempt"))?;
        }
        if durable {
            for _ in 0..2 {
                let lookup = timeout(Duration::from_secs(5), lookups.next())
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("missing status request"))?;
                without_private(&lookup.payload);
                let request = peer::StatusRequest::decode_from_slice(&lookup.payload)?;
                assert_eq!(request.idempotency_key.as_deref(), Some("role-wait-1"));
            }
        }
        timeout(Duration::from_secs(2), renewals.next())
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing lease renewal"))?;
        let idle = operator.activity(&setup, &host).await?;
        without_private(&idle.encode_to_vec());
        assert!(idle.entries.is_empty());
        remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
        if wait_flag == "--queue-for-seconds" {
            host.reconcile(0).await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let (request_id, ()) = tokio::try_join!(waiting, advertise)?;
    if wait_flag == "--queue-for-seconds" {
        assert!(sends.next().now_or_never().is_none(), "queued body sent more than once");
    }
    let mut command = broker
        .peer_process("quinn")?
        .ok_or_else(|| anyhow::anyhow!("missing sender"))?;
    command.args(["status", "--request-id", "role-wait-1"]);
    let receipt = super::super::packaged_tests::invoke(command, None).await?;
    without_private(receipt.as_bytes());
    let receipt: serde_json::Value = serde_json::from_str(&receipt)?;
    assert_eq!(
        receipt,
        serde_json::json!({"status":"accepted", "message_id":request_id, "reserved_turns":0, "turn_limit":3})
    );
    assert_eq!(invoke_send(&broker, "role-wait-1", wait_flag).await?, request_id);

    let remy_id = reviewer
        .peer_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing remy peer"))?;
    let sage_id = helper
        .peer_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing sage peer"))?;

    host.reconcile(0).await?;
    let remy_batch = receive(&remy, &reviewer).await?;
    assert_eq!(remy_batch.batch.message_ids, [request_id.as_str()]);
    assert_eq!(remy_batch.messages.len(), 1);
    assert_eq!(remy_batch.messages[0].text.as_deref(), Some(PRIVATE));
    assert!(
        sage.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await
        .is_err_and(denied)
    );
    assert!(
        remy.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: helper.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await
        .is_err_and(denied)
    );

    let remy_peer = trogon_peer::PeerId::parse(&remy_id)?;
    let sage_peer = trogon_peer::PeerId::parse(&sage_id)?;
    let store = setup.peer_store().await?;
    let remy_history = store.history(&remy_peer).await?;
    let sage_history = store.history(&sage_peer).await?;
    drop(store);
    assert_eq!(remy_history.state().inbox.len(), 1);
    assert_eq!(
        remy_history.state().inbox[0].message.message_id.as_deref(),
        Some(request_id.as_str())
    );
    assert!(sage_history.state().inbox.is_empty());

    let activity = operator.activity(&setup, &host).await?;
    without_private(&activity.encode_to_vec());
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(request_id.as_str())
            && entry.sender_agent_id.as_deref() == Some("quinn")
            && entry.recipient_agent_id.as_deref() == Some("remy")
    }));

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
