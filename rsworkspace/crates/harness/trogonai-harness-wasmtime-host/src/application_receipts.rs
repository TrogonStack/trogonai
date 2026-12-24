use super::*;
use crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError as E;
use crate::json_object::object;
use session_store::SessionError as S;
use trogonai_harness_session::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};
use trogonai_harness_subagent::{command::Command, create_store, name::OperationId, tool_host::options::Defaults};

use super::constants::{MAX_BYTES, MAX_RECEIPTS};

/// The persisted document holding every retained receipt under `root`.
pub(super) fn receipts_document(root: &str, receipts: &[serde_json::Value]) -> serde_json::Value {
    object([
        ("version", serde_json::Value::from(1)),
        ("root", serde_json::Value::from(root)),
        ("receipts", serde_json::Value::Array(receipts.to_vec())),
    ])
}

#[expect(
    clippy::expect_used,
    reason = "a fixed ASCII file name is always a valid managed name"
)]
fn receipt_name() -> ManagedName {
    ManagedName::new("application-authority.json").expect("static name")
}

async fn read(cap: &mut SessionChildCapability, root: &SessionId) -> Result<Vec<serde_json::Value>, E> {
    let file = match cap
        .open_file_read_only(ManagedChildKind::SubagentControl, &receipt_name())
        .await
    {
        Ok(file) => file,
        Err(ChildStoreError::NotFound) => return Ok(Vec::new()),
        Err(error) => return Err(transaction_child_error(error)),
    };
    let bytes = file.read_to_end(MAX_BYTES).await.map_err(transaction_child_error)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| E::InvalidRecord)?;
    if value["version"] != 1 || value["root"].as_str() != Some(root.as_str()) {
        return Err(E::InvalidRecord);
    }
    let receipts = value["receipts"].as_array().ok_or(E::InvalidRecord)?;
    if receipts.len() > MAX_RECEIPTS {
        return Err(E::TooLarge);
    }
    Ok(receipts.clone())
}

async fn retain_live_receipts(
    sessions: &NativeEmbedSessionStore,
    cap: &mut SessionChildCapability,
    root: &SessionId,
    receipts: Vec<serde_json::Value>,
) -> Result<Vec<serde_json::Value>, E> {
    let reservations = create_store::Store::new(cap, root.clone())
        .load_optional()
        .await
        .map_err(|_| E::InvalidRecord)?;
    let registry = trogonai_harness_subagent::child_state::Store::new(cap, root.clone())
        .load()
        .await
        .map_err(|_| E::InvalidRecord)?;
    let mut retained = Vec::new();
    for receipt in receipts {
        let operation =
            OperationId::new(receipt["operation"].as_str().ok_or(E::InvalidRecord)?).map_err(|_| E::InvalidRecord)?;
        let child = SessionId::new(receipt["child"].as_str().ok_or(E::InvalidRecord)?).map_err(|_| E::InvalidRecord)?;
        let outstanding = reservations
            .as_ref()
            .is_some_and(|record| record.has_outstanding(&operation));
        let keep = match receipt["kind"].as_str() {
            Some("create") => {
                let pending = outstanding
                    || reservations
                        .as_ref()
                        .is_some_and(|record| record.find(&operation).is_some());
                if pending {
                    if sessions
                        .load_encoded(&child)
                        .await
                        .map_err(|_| E::Unavailable)?
                        .is_none()
                    {
                        true
                    } else {
                        let mut capability = sessions
                            .session_store()
                            .open_subagent_control_read_only(&child)
                            .await
                            .map_err(|_| E::Unavailable)?;
                        let control =
                            trogonai_harness_subagent::control_store::Store::new(&mut capability, child.clone())
                                .load_optional()
                                .await
                                .map_err(|_| E::InvalidRecord)?;
                        !control.is_some_and(|control| {
                            control.child_id == child && control.parent_id.as_ref() == Some(root)
                        })
                    }
                } else {
                    false
                }
            }
            Some("managed") => {
                if outstanding {
                    true
                } else {
                    let expected = trogonai_harness_subagent::child_state::parse_registry(
                        receipt["registry"].as_str().ok_or(E::InvalidRecord)?,
                        root.as_str(),
                    )
                    .map_err(|_| E::InvalidRecord)?;
                    let expected = expected
                        .children
                        .iter()
                        .find(|held| held.id == child)
                        .ok_or(E::InvalidRecord)?;
                    registry.children.iter().any(|held| {
                        held.id == child
                            && held.active.is_some()
                            && held.active == expected.active
                            && held.work_generation == expected.work_generation
                            && held.kind == expected.kind
                    })
                }
            }
            _ => return Err(E::InvalidRecord),
        };
        if keep {
            retained.push(receipt);
        }
    }
    Ok(retained)
}

/// These receipts retain host provenance only. Scheduler state still lives in its canonical records.
#[expect(
    clippy::expect_used,
    reason = "a fixed ASCII file name is always a valid managed name"
)]
pub(super) async fn remember(
    sessions: &NativeEmbedSessionStore,
    root: &SessionId,
    receipt: serde_json::Value,
) -> Result<(), E> {
    let mut cap = sessions
        .session_store()
        .open_subagent_control_writable(root)
        .await
        .map_err(|_| E::Unavailable)?;
    let host = sessions.host();
    let _lock = cap
        .acquire_timed_advisory_lock(
            ManagedChildKind::SubagentControl,
            &ManagedName::new("application-authority.lock").expect("static name"),
            Duration::from_secs(2),
            host.clock.as_ref(),
            host.timer,
            host.cancel,
        )
        .await
        .map_err(transaction_child_error)?;
    let receipts = read(&mut cap, root).await?;
    let mut receipts = retain_live_receipts(sessions, &mut cap, root, receipts).await?;
    if let Some(index) = receipts
        .iter()
        .position(|existing| existing["operation"] == receipt["operation"])
    {
        let existing = &receipts[index];
        if existing == &receipt {
            return Ok(());
        }
        let mut held_startup = existing["startup"].clone();
        let mut proposed_startup = receipt["startup"].clone();
        if let Some(object) = held_startup.as_object_mut() {
            object.remove("timestamp");
        }
        if let Some(object) = proposed_startup.as_object_mut() {
            object.remove("timestamp");
        }
        let registry = trogonai_harness_subagent::child_state::Store::new(&mut cap, root.clone())
            .load()
            .await
            .map_err(|_| E::InvalidRecord)?;
        if existing["kind"] != "managed"
            || receipt["kind"] != "managed"
            || existing["child"] != receipt["child"]
            || held_startup != proposed_startup
            || registry
                .find_by_operation(receipt["operation"].as_str().ok_or(E::InvalidRecord)?)
                .is_some()
        {
            return Err(E::Unauthorized);
        }
        receipts.remove(index);
    }
    if receipts.len() == MAX_RECEIPTS {
        return Err(E::CapacityExceeded);
    }
    receipts.push(receipt);
    let bytes = serde_json::to_vec(&receipts_document(root.as_str(), &receipts)).map_err(|_| E::InvalidRecord)?;
    if bytes.len() > MAX_BYTES {
        return Err(E::TooLarge);
    }
    cap.atomic_replace(ManagedChildKind::SubagentControl, &receipt_name(), &bytes)
        .await
        .map_err(transaction_child_error)?;
    Ok(())
}

pub(super) async fn restore(
    backend: &NativeSessionBackend,
    scope: &StoreScope,
    root: &SessionId,
) -> Result<(), session_store::SessionError> {
    let mut cap = backend
        .sessions
        .session_store()
        .open_subagent_control_read_only(root)
        .await
        .map_err(|_| S::Unavailable)?;
    let receipts = read(&mut cap, root).await.map_err(|_| S::InvalidRecord)?;
    let reservations = create_store::Store::new(&mut cap, root.clone())
        .load_optional()
        .await
        .map_err(|_| S::InvalidRecord)?;
    let registry = trogonai_harness_subagent::child_state::Store::new(&mut cap, root.clone())
        .load()
        .await
        .map_err(|_| S::InvalidRecord)?;
    for receipt in receipts {
        let operation =
            OperationId::new(receipt["operation"].as_str().ok_or(S::InvalidRecord)?).map_err(|_| S::InvalidRecord)?;
        let child = SessionId::new(receipt["child"].as_str().ok_or(S::InvalidRecord)?).map_err(|_| S::InvalidRecord)?;
        match receipt["kind"].as_str() {
            Some("create") => {
                let Some(entry) = reservations.as_ref().and_then(|record| record.find(&operation)) else {
                    continue;
                };
                if entry.child_id != child
                    || receipt["fingerprint"].as_str() != Some(entry.request_fingerprint.as_hash().to_string().as_str())
                {
                    return Err(S::InvalidRecord);
                }
                let defaults: Defaults =
                    serde_json::from_value(receipt["defaults"].clone()).map_err(|_| S::InvalidRecord)?;
                let mut command =
                    trogonai_harness_tools::subagent::decode(&receipt["arguments"]).map_err(|_| S::InvalidRecord)?;
                let Command::Create(create) = &mut command else {
                    return Err(S::InvalidRecord);
                };
                create.configuration.permission_mode =
                    serde_json::from_value(receipt["permission_mode"].clone()).map_err(|_| S::InvalidRecord)?;
                trogonai_harness_subagent::tool_host::apply_create_defaults(create, &defaults);
                scope
                    .admit_child(root.clone(), entry.clone(), create.configuration.clone())
                    .map_err(|_| S::Failed)?;
            }
            Some("managed") => {
                let expected = trogonai_harness_subagent::child_state::parse_registry(
                    receipt["registry"].as_str().ok_or(S::InvalidRecord)?,
                    root.as_str(),
                )
                .map_err(|_| S::InvalidRecord)?;
                let Some(expected) = expected.children.iter().find(|held| held.id == child) else {
                    return Err(S::InvalidRecord);
                };
                let Some(held) = registry.children.iter().find(|held| held.id == child) else {
                    continue;
                };
                if held.active != expected.active
                    || held.work_generation != expected.work_generation
                    || held.kind != expected.kind
                {
                    continue;
                }
                let request: trogonai_harness_agent::subagent_execution::tool_host_runtime::managed::ManagedChildRequest = serde_json::from_value(receipt["startup"].clone()).map_err(|_| S::InvalidRecord)?;
                if request.child != child || request.parent != *root || request.work != operation.as_str() {
                    return Err(S::InvalidRecord);
                }
                scope
                    .authority
                    .application(|app| app.startup(request))
                    .map_err(|_| S::Failed)?;
                scope.admit_managed(held.clone()).map_err(|_| S::Failed)?;
                scope.authority.managed_committed(held);
            }
            _ => return Err(S::InvalidRecord),
        }
    }
    Ok(())
}
