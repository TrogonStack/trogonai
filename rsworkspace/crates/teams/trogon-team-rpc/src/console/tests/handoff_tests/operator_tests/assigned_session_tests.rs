//! Packaged TLS handoff under assignment-backed Session admission.
//!
//! Pins matching v2 owners and v2 assignment inventory are written here as
//! synthetic test-only records through the protected storage wire format. They
//! take Setup's legacy v1 bindings as the base and do not call the sealed
//! Session publisher APIs.

use super::super::{agent, denied};
use super::packaged_tests::invoke;
use super::*;
use anyhow::{anyhow, ensure};
use async_nats::ServerError;
use async_nats::jetstream::kv;
use futures::StreamExt;
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc::Receiver;

const DENIAL_TIMEOUT: Duration = Duration::from_secs(2);

const BROKER_ACCOUNT: &str = "demo-broker";
const NAMESPACE: &str = "acp";
const AUTHOR: &str = "author-agent";
const REVIEWER: &str = "reviewer-agent";

fn binding_key(caller: &str) -> String {
    format!("{}.{}", hex::encode("demo"), hex::encode(caller))
}

fn assignment_key(session_id: &str, attempt_id: &str) -> String {
    format!(
        "{}.{}.{}.{}",
        hex::encode(BROKER_ACCOUNT),
        hex::encode(NAMESPACE),
        hex::encode(session_id),
        hex::encode(attempt_id)
    )
}

fn digest(seed: u8) -> String {
    hex::encode([seed; 32])
}

fn expires_at_ms() -> Result<u64> {
    let deadline = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| anyhow!("clock"))?
        + Duration::from_secs(600);
    u64::try_from(deadline.as_millis()).map_err(|_| anyhow!("expiry"))
}

/// Upgrade a Setup v1 owner into a synthetic v2 owner pinned to matching inventory.
pub(in crate::console::tests::handoff_tests) async fn provision_assigned_owner(
    sessions: &kv::Store,
    assignments: &kv::Store,
    caller: &str,
) -> Result<String> {
    let entry = sessions
        .entry(&binding_key(caller))
        .await?
        .ok_or_else(|| anyhow!("missing legacy binding for {caller}"))?;
    let mut owner: Value = serde_json::from_slice(&entry.value)?;
    ensure!(owner["version"] == 1, "expected legacy v1 owner for {caller}");
    let session_id = owner["session_id"]
        .as_str()
        .ok_or_else(|| anyhow!("session_id"))?
        .to_owned();
    let attempt_id = format!("attempt-{caller}");
    let start_digest = digest(0x33);
    let plan_digest = digest(0x11);
    // Setup provisions Agent revision 1 with configuration seed 1.
    let configuration_digest = hex::encode(&setup::configuration_ref(1).configuration_digest.value);
    let expires_at_ms = expires_at_ms()?;

    // The inventory stores the owner fields and the launch pins together.
    // Only the binding stores the inventory revision.
    let mut pin = json!({
        "broker_account": BROKER_ACCOUNT,
        "namespace": NAMESPACE,
        "attempt_id": attempt_id,
        "start_digest": start_digest,
        "plan_digest": plan_digest,
        "configuration_digest": configuration_digest,
        "expires_at_ms": expires_at_ms,
    });
    let mut inventory = owner.clone();
    inventory["version"] = json!(2);
    inventory
        .as_object_mut()
        .ok_or_else(|| anyhow!("owner"))?
        .extend(pin.as_object().ok_or_else(|| anyhow!("pin"))?.clone());
    let inventory_key = assignment_key(&session_id, &attempt_id);
    let revision = assignments
        .create(&inventory_key, serde_json::to_vec(&inventory)?.into())
        .await?;
    pin["revision"] = json!(revision);
    owner["version"] = json!(2);
    owner["assignment"] = pin;
    sessions
        .put(&binding_key(caller), serde_json::to_vec(&owner)?.into())
        .await?;
    Ok(inventory_key)
}

#[tokio::test]
async fn packaged_workers_complete_under_pinned_session_inventory() -> Result<()> {
    let broker = Broker::start().await?;
    let Some(mut enroll) = broker.peer_process("remy")? else {
        // Cargo unit tests do not receive the packaged binary. Bazel supplies it.
        return Ok(());
    };
    let command = |caller| {
        broker
            .peer_process(caller)?
            .ok_or_else(|| anyhow!("missing peer executable"))
    };
    let service = broker.service().await?;
    let setup = Setup::with_callers(
        jetstream::new(service.clone()),
        &[("quinn", AUTHOR), ("remy", REVIEWER)],
    )
    .await?;
    let host = Arc::new(
        Arc::into_inner(setup.host().await?)
            .ok_or_else(|| anyhow!("host still shared"))?
            .with_required_session_assignments(),
    );
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;

    // Legacy v1 bindings remain present but cannot enroll before pins.
    assert!(
        broker
            .rpc("remy")
            .await?
            .enroll(&enrollment("remy", "one"))
            .await
            .is_err_and(denied)
    );
    assert!(
        broker
            .rpc("quinn")
            .await?
            .enroll(&enrollment("quinn", "one"))
            .await
            .is_err_and(denied)
    );

    let sessions = setup.js.get_key_value("TEAM_SESSIONS").await?;
    let assignments = setup
        .js
        .create_key_value(kv::Config {
            bucket: "TEAM_SESSION_ASSIGNMENTS".into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let remy_inventory = provision_assigned_owner(&sessions, &assignments, "remy").await?;
    provision_assigned_owner(&sessions, &assignments, "quinn").await?;

    enroll.arg("enroll");
    let reviewer = invoke(enroll, None).await?;
    let task = agent::assignment_text().await?;
    let send = async || -> Result<String> {
        let mut process = command("quinn")?;
        process.args(["send", "--to", &reviewer, "--request-id", "assigned-review"]);
        invoke(process, Some(&task)).await
    };
    let id = send().await?;
    assert!(!id.is_empty());
    assert_eq!(send().await?, id);

    let activity = operator.activity(&setup, &host).await?;
    assert_eq!(activity.entries.len(), 1);
    assert_eq!(activity.entries[0].handoff_id.as_deref(), Some(id.as_str()));
    assert_eq!(activity.entries[0].sender_agent_id.as_deref(), Some(AUTHOR));
    assert_eq!(activity.entries[0].recipient_agent_id.as_deref(), Some(REVIEWER));

    host.reconcile(0).await?;

    let mut review = command("remy")?;
    review.args(["run", "--acp-prefix", "checkout_reviewer", "--max-turns", "1"]);
    let reviewed = agent::responder(broker.service().await?, "checkout_reviewer", "session-remy", task).await?;
    ensure!(invoke(review, None).await?.is_empty(), "review emitted private output");
    let reply = reviewed.await??;

    host.reconcile(1).await?;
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
            .all(|entry| entry.status.as_deref() == Some("acknowledged"))
    );
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| entry.reply_to.as_deref() == Some(&id))
            .count(),
        1
    );
    for entry in &activity.entries {
        let (sender, recipient) = if entry.reply_to.as_deref() == Some(&id) {
            (REVIEWER, AUTHOR)
        } else {
            (AUTHOR, REVIEWER)
        };
        assert_eq!(entry.sender_agent_id.as_deref(), Some(sender));
        assert_eq!(entry.recipient_agent_id.as_deref(), Some(recipient));
    }
    assert_eq!(activity.agents.len(), 2);
    assert!(
        activity
            .agents
            .iter()
            .any(|agent| agent.agent_id.as_deref() == Some(AUTHOR))
    );
    assert!(
        activity
            .agents
            .iter()
            .any(|agent| agent.agent_id.as_deref() == Some(REVIEWER))
    );

    // Revoke only the inventory while the reviewer has an active attachment.
    let remy = broker.rpc("remy").await?;
    let attached = remy.enroll(&enrollment("remy", "two")).await?;
    let prepare = peer::PrepareBatchRequest {
        attachment_ref: attached.attachment.attachment_ref.clone(),
        ..Default::default()
    };
    remy.prepare_batch(&prepare).await?;
    assignments.delete(&remy_inventory).await?;
    assert!(remy.prepare_batch(&prepare).await.is_err_and(denied));
    assert!(remy.enroll(&enrollment("remy", "two")).await.is_err_and(denied));
    let remy_binding = sessions
        .entry(&binding_key("remy"))
        .await?
        .ok_or_else(|| anyhow!("reviewer binding removed with inventory"))?;
    ensure!(
        remy_binding.operation == kv::Operation::Put,
        "reviewer binding must remain after inventory revocation"
    );
    let remy_owner: Value = serde_json::from_slice(&remy_binding.value)?;
    assert_eq!(remy_owner["version"], 2);
    assert!(remy_owner.get("assignment").is_some());

    let withdrawn = operator.activity(&setup, &host).await?;
    assert!(withdrawn.entries.is_empty());
    assert_eq!(withdrawn.agents.len(), 1);
    assert_eq!(withdrawn.agents[0].agent_id.as_deref(), Some(AUTHOR));
    broker.rpc("quinn").await?.enroll(&enrollment("quinn", "two")).await?;

    server.stop().await.map_err(|_| anyhow!("stop"))?;
    Ok(())
}

async fn assert_publish_denied(
    client: &async_nats::Client,
    errors: &mut Receiver<ServerError>,
    subject: &str,
) -> Result<()> {
    client.publish(subject.to_owned(), "unauthorized".into()).await?;
    client.flush().await?;
    let error = timeout(DENIAL_TIMEOUT, errors.recv())
        .await
        .map_err(|_| anyhow!("permissions denial timed out for {subject}"))?
        .ok_or_else(|| anyhow!("missing permissions denial for {subject}"))?;
    assert_eq!(
        error,
        ServerError::Other(format!("Permissions Violation for Publish to {subject:?}"))
    );
    Ok(())
}

async fn snapshot_entry(store: &kv::Store, key: &str) -> Result<(u64, Vec<u8>)> {
    let entry = store
        .entry(key)
        .await?
        .ok_or_else(|| anyhow!("missing protected entry {key}"))?;
    ensure!(
        entry.operation == kv::Operation::Put,
        "protected entry {key} must be a live put"
    );
    Ok((entry.revision, entry.value.to_vec()))
}

#[tokio::test]
async fn peer_callers_cannot_modify_either_session_authority_bucket() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::with_callers(
        jetstream::new(service.clone()),
        &[("quinn", AUTHOR), ("remy", REVIEWER)],
    )
    .await?;
    let sessions = setup.js.get_key_value("TEAM_SESSIONS").await?;
    let assignments = setup
        .js
        .create_key_value(kv::Config {
            bucket: "TEAM_SESSION_ASSIGNMENTS".into(),
            history: 5,
            ..Default::default()
        })
        .await?;

    let mut protected = Vec::new();
    for caller in ["quinn", "remy"] {
        let inventory = provision_assigned_owner(&sessions, &assignments, caller).await?;
        for (store, key) in [(&sessions, binding_key(caller)), (&assignments, inventory)] {
            let before = snapshot_entry(store, &key).await?;
            protected.push((store, key, before));
        }
    }

    for caller in ["quinn", "remy"] {
        let (client, mut errors) = broker.worker_with_errors(caller).await?;
        // Prove the same connection can deliver its own authorized Peer traffic.
        let route = format!("peer.v1.{caller}.PeerService.Enroll");
        let mut received = service.subscribe(route.clone()).await?;
        // Wait for the server to process SUB before publishing on another connection.
        setup.js.query_account().await?;
        client.publish(route, "alive".into()).await?;
        client.flush().await?;
        let message = timeout(DENIAL_TIMEOUT, received.next())
            .await?
            .ok_or_else(|| anyhow!("Peer subscription closed"))?;
        assert_eq!(message.payload.as_ref(), b"alive");
        for (store, key, before) in &protected {
            let subject = format!("$KV.{}.{key}", store.name);
            assert_publish_denied(&client, &mut errors, &subject).await?;
            assert_eq!(&snapshot_entry(store, key).await?, before);
        }
    }
    Ok(())
}
