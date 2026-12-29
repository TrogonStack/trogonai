use super::super::{Broker, Setup, assignment, enrollment, receive};
use anyhow::{Context, Result, ensure};
use async_nats::jetstream;
use trogonai_proto::peers::v1alpha1 as peer;

/// Seven senders stay under the 10/minute and 16-unsettled sender caps while
/// filling Remy's 64-slot pending inbox without waiting out the rate window.
const SENDERS: [&str; 7] = ["s0", "s1", "s2", "s3", "s4", "s5", "s6"];
/// Per-sender fill counts. `s0` keeps two rate slots for the deferred Remy
/// obligation and the unrelated Sage delivery exercised below.
const FILL_COUNTS: [usize; 7] = [8, 10, 10, 9, 9, 9, 9];

fn status_key(attachment: &peer::EnrollResponse, key: &str) -> peer::StatusRequest {
    peer::StatusRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        idempotency_key: Some(key.into()),
    }
}

async fn intake_ids(setup: &Setup, peer_id: &str) -> Result<Vec<String>> {
    let id = trogon_peer::PeerId::parse(peer_id)?;
    let store = setup.peer_store().await?;
    let history = store.history(&id).await?;
    drop(store);
    let state = history.state();
    let ids = state
        .inbox
        .iter()
        .filter_map(|entry| entry.message.message_id.clone())
        .collect::<Vec<_>>();
    Ok(ids)
}

#[tokio::test]
async fn saturated_inbox_defers_intake_while_scheduler_rotates_other_recipients() -> Result<()> {
    assert_eq!(FILL_COUNTS.iter().sum::<usize>(), 64);

    let names: Vec<_> = SENDERS.into_iter().chain(["remy", "sage"]).collect();
    let callers: Vec<_> = names.iter().map(|&name| (name, name)).collect();
    let broker = Broker::start_with(&names, None).await?;
    let service = broker.service().await?;
    let setup = Setup::with_callers(jetstream::new(service.clone()), &callers).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;

    let remy = broker.rpc("remy").await?;
    let sage = broker.rpc("sage").await?;
    let mut reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    // An idempotent enrollment returns the old deadline. Keep the recipient
    // offline during the fill so preparation starts with a fresh lease.
    remy.detach(&peer::DetachRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
    })
    .await?;
    let helper = sage.enroll(&enrollment("sage", "one")).await?;
    let remy_peer = reviewer
        .peer_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing remy peer"))?;
    let sage_peer = helper
        .peer_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing sage peer"))?;

    for (name, count) in SENDERS.into_iter().zip(FILL_COUNTS) {
        let client = broker.rpc(name).await?;
        let lead = client.enroll(&enrollment(name, "one")).await?;
        for number in 0..count {
            let key = format!("fill-{name}-{number}");
            let accepted = client
                .send(&assignment(&lead, &reviewer, &key))
                .await
                .with_context(|| format!("accept {key}"))?;
            ensure!(accepted.message.is_set(), "fill accept {key}");
        }
    }
    host.reconcile(0).await?;
    let full = intake_ids(&setup, &remy_peer).await?;
    assert_eq!(full.len(), 64);
    assert!(intake_ids(&setup, &sage_peer).await?.is_empty());

    // Reattach the original connector after the fill, even on a slow host.
    let primary = broker.rpc("s0").await?;
    let lead = primary.enroll(&enrollment("s0", "one")).await?;
    let deferred = primary.send(&assignment(&lead, &reviewer, "deferred-remy")).await?;
    ensure!(deferred.message.is_set(), "deferred accept");
    let deferred_id = deferred
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("deferred id"))?;
    let unrelated = primary.send(&assignment(&lead, &helper, "unrelated-sage")).await?;
    ensure!(unrelated.message.is_set(), "sage accept");
    let sage_id = unrelated
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("sage id"))?;

    host.reconcile(1).await?;

    assert_eq!(intake_ids(&setup, &remy_peer).await?, full);
    assert_eq!(intake_ids(&setup, &sage_peer).await?, [sage_id.as_str()]);

    let activity = setup.activity(&host).await?;
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(deferred_id.as_str()) && entry.status.as_deref() == Some("accepted")
    }));
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(sage_id.as_str()) && entry.status.as_deref() == Some("queued")
    }));

    // Live enrollment for sender status: accepted metadata without intake.
    let lead = primary.enroll(&enrollment("s0", "one")).await?;
    let deferred_status = primary
        .status(&status_key(&lead, "deferred-remy"))
        .await
        .context("deferred status")?;
    assert_eq!(deferred_status.message, deferred.message);
    assert_eq!(
        deferred_status.status.and_then(|value| value.as_known()),
        Some(peer::MessageStatus::MESSAGE_STATUS_ACCEPTED)
    );

    // Free Remy inbox capacity, then replace the host before the deferred retry.
    reviewer = remy.enroll(&enrollment("remy", "reader")).await?;
    let prepared = receive(&remy, &reviewer).await.context("prepare at capacity")?;
    ensure!(!prepared.batch.message_ids.is_empty(), "expected a Remy batch");
    // Preparation alone must not free capacity.
    host.reconcile(2).await?;
    // Recover the outstanding presentation on a replacement connector.
    remy.detach(&peer::DetachRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
    })
    .await?;
    reviewer = remy.enroll(&enrollment("remy", "replacement")).await?;
    assert_eq!(receive(&remy, &reviewer).await?.batch.batch_id, prepared.batch.batch_id);
    assert_eq!(intake_ids(&setup, &remy_peer).await?, full);
    remy.acknowledge_batch(&peer::AcknowledgeBatchRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
        batch_id: prepared.batch.batch_id.clone(),
    })
    .await
    .context("acknowledge prepared assignment")?;
    assert_eq!(intake_ids(&setup, &remy_peer).await?, full);

    server.stop().await.map_err(|_| anyhow::anyhow!("stop host"))?;
    drop(host);
    service.drain().await?;

    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&replacement).await?;
    setup.js.query_account().await?;

    // Re-authenticate workers against the replacement host with live enrollments.
    let remy = broker.rpc("remy").await?;
    let primary = broker.rpc("s0").await?;
    reviewer = remy.enroll(&enrollment("remy", "replacement")).await?;
    assert_eq!(reviewer.peer_id.as_deref(), Some(remy_peer.as_str()));
    host.reconcile(0).await?;
    let mut expected = full;
    expected.push(deferred_id.clone());
    assert_eq!(intake_ids(&setup, &remy_peer).await?, expected);

    let lead = primary.enroll(&enrollment("s0", "one")).await?;
    let resumed = primary
        .status(&status_key(&lead, "deferred-remy"))
        .await
        .context("status after replacement")?;
    assert_eq!(resumed.message.message_id.as_deref(), Some(deferred_id.as_str()));
    assert_eq!(
        resumed.status.and_then(|value| value.as_known()),
        Some(peer::MessageStatus::MESSAGE_STATUS_INTAKE_RECORDED)
    );

    // A second reconcile must not duplicate intake.
    host.reconcile(1).await?;
    assert_eq!(intake_ids(&setup, &remy_peer).await?, expected);
    server.stop().await.map_err(|_| anyhow::anyhow!("stop replacement"))?;
    Ok(())
}
