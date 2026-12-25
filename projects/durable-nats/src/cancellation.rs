//! Durable run cancellation.
//!
//! A cancel request commits in one origin revision: it writes a cancellation
//! record, settles the target through the normal settlement path, and fences
//! new normal child work. Workers later observe the record at heartbeat and
//! acknowledge it. Effect evidence stays separate from the terminal promise
//! state so a caller never reads `rejected_canceled` as proof that an external
//! effect did not happen.

use std::collections::HashSet;

use sha2::{Digest, Sha256};

use crate::protocol::{
    CancelAckData, CancelGetData, CancelReconcileData, CancelRequestData, EffectCertainty,
    ReconcileOutcome, RequestHead, Tags, CANCEL_ACK_CONFLICT_CODE, CANCEL_INTENT_CONFLICT_CODE,
    CANCEL_LEASE_HOLDER_MISMATCH_CODE, CANCEL_NOT_ACQUIRED_CODE, CANCEL_NOT_FOUND_CODE,
    CANCEL_PARENT_CANCELED_CODE, CANCEL_REASON_VERSION, CANCEL_RECONCILE_CONFLICT_CODE,
    CANCEL_UNSUPPORTED_REASON_VERSION_CODE,
};
use crate::store::{
    CancelChildSummary, CancelCleanup, CancelDetachedSummary, CancelEffect, CancelLease,
    CancelReason, CancelReconciliation, CancelWorkerAck, CancellationNotice, CancellationRecord,
    OriginState, MAX_CANCEL_CHILD_SUMMARIES, MAX_CANCEL_DETACHED_SUMMARIES,
};

const STAGE_ACCEPTED: &str = "accepted";
const STAGE_WORKER_OBSERVED: &str = "worker_observed";
const STAGE_ACKNOWLEDGED: &str = "acknowledged";
const STAGE_RECONCILED: &str = "reconciled";

const WINNER_CANCELED: &str = "canceled";
const WINNER_COMPLETED_BEFORE_CANCEL: &str = "completed_before_cancel";

/// Returns `Some(true)` for a detached journal child (`<parent>.d<seq>` or
/// `<parent>/d<seq>`), `Some(false)` for a normal journal child, and `None`
/// when the id is not a journal child at all.
pub fn journal_child_form(parent: &str, child: &str) -> Option<bool> {
    let rest = child.strip_prefix(parent)?;
    let rest = rest.strip_prefix('/').or_else(|| rest.strip_prefix('.'))?;
    let (detached, digits) = match rest.strip_prefix('d') {
        Some(digits) => (true, digits),
        None => (false, rest),
    };
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        Some(detached)
    } else {
        None
    }
}

fn child_is_detached(
    parent: &str,
    child_id: &str,
    tags: &std::collections::HashMap<String, String>,
) -> bool {
    tags.get(crate::protocol::TAG_SCOPE).map(String::as_str) == Some("global")
        || journal_child_form(parent, child_id) == Some(true)
}

pub(crate) fn marker_id_belongs_to(owner: &str, marker_id: &str, kind: &str) -> bool {
    for sep in ['/', '.'] {
        let prefix = format!("{owner}{sep}{kind}{sep}");
        let Some(rest) = marker_id.strip_prefix(&prefix) else {
            continue;
        };
        if rest.is_empty() {
            continue;
        }
        if kind != "inflight" || rest.bytes().all(|byte| byte.is_ascii_digit()) {
            return true;
        }
    }
    false
}

fn marker_owner_canceled(state: &OriginState, marker_id: &str, tags: &Tags) -> Option<String> {
    let kind = if tags.get(crate::journal::TAG_MARKER).map(String::as_str)
        == Some(crate::journal::MARKER_INFLIGHT)
    {
        "inflight"
    } else if tags.contains_key(crate::journal::TAG_VERSION) {
        "version"
    } else {
        return None;
    };
    let mut owners: Vec<String> = state
        .cancellations
        .iter()
        .filter(|(_, record)| record.winner == WINNER_CANCELED)
        .map(|(owner, _)| owner.clone())
        .filter(|owner| marker_id_belongs_to(owner, marker_id, kind))
        .collect();
    owners.sort();
    owners.into_iter().next()
}

/// A create is fenced when its `workflow:parent` names a run whose
/// cancellation won and the child is not detached. In-flight and version
/// markers are also fenced by the canceled run that owns their journal id,
/// even when they carry no parent tag. A cancellation that lost to completion
/// fences nothing.
pub fn canceled_parent(state: &OriginState, child_id: &str, tags: &Tags) -> Option<String> {
    if let Some(parent) = tags
        .get(crate::protocol::TAG_PARENT)
        .filter(|parent| !parent.is_empty())
    {
        if !child_is_detached(parent, child_id, &tags.0)
            && state
                .cancellations
                .get(parent)
                .is_some_and(|record| record.winner == WINNER_CANCELED)
        {
            return Some(parent.clone());
        }
    }
    marker_owner_canceled(state, child_id, tags)
}

pub fn parent_canceled_data(parent: &str) -> serde_json::Value {
    serde_json::json!({
        "code": CANCEL_PARENT_CANCELED_CODE,
        "message": "parent run is canceled",
        "parent": parent,
    })
}

pub fn parent_canceled_response(kind: &str, corr_id: &str, parent: &str) -> Vec<u8> {
    crate::protocol::response(kind, corr_id, 409, parent_canceled_data(parent))
}

fn error(kind: &str, corr_id: &str, status: i32, code: &str, message: &str) -> Vec<u8> {
    crate::protocol::response(
        kind,
        corr_id,
        status,
        serde_json::json!({ "code": code, "message": message }),
    )
}

fn error_with_record(
    kind: &str,
    corr_id: &str,
    status: i32,
    code: &str,
    message: &str,
    record: &CancellationRecord,
) -> Vec<u8> {
    crate::protocol::response(
        kind,
        corr_id,
        status,
        serde_json::json!({
            "code": code,
            "message": message,
            "cancellation": record,
        }),
    )
}

fn non_empty(value: String) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

fn intent_digest(id: &str, cancel_id: &str, reason: &CancelReason) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"cancel-intent-v1\0");
    for part in [
        id,
        cancel_id,
        &reason.version.to_string(),
        &reason.code,
        &reason.detail,
        reason.requester.as_deref().unwrap_or(""),
    ] {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

fn ack_digest(pid: &str, version: i32, effect: &CancelEffect, cleanup: &CancelCleanup) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"cancel-ack-v1\0");
    for part in [
        pid,
        &version.to_string(),
        effect.certainty.as_str(),
        effect.evidence.as_deref().unwrap_or(""),
        cleanup.outcome.as_str(),
    ] {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

fn reconcile_digest(outcome: ReconcileOutcome, evidence: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"cancel-reconcile-v1\0");
    for part in [outcome.as_str(), evidence] {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

fn current_lease(state: &OriginState, id: &str) -> Option<CancelLease> {
    let task = state.tasks.get(id)?;
    if task.state != "acquired" {
        return None;
    }
    Some(CancelLease {
        pid: task.pid.clone()?,
        version: task.version,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InflightMarkerRef {
    pub child_id: String,
    pub marker_id: String,
}

fn normal_child_tree(state: &OriginState, root: &str) -> Vec<String> {
    let mut ids = vec![root.to_owned()];
    let mut index = 0;
    while index < ids.len() {
        let parent = ids[index].clone();
        for child in direct_children(state, &parent)
            .into_iter()
            .filter(|child| !child.detached)
        {
            if !ids.contains(&child.id) {
                ids.push(child.id);
            }
        }
        index += 1;
    }
    ids
}

/// Pending in-flight markers under the cancellation tree rooted at `root`.
/// Detached and parentless children are not part of that tree.
pub fn pending_inflight_markers(state: &OriginState, root: &str) -> Vec<InflightMarkerRef> {
    let owners = normal_child_tree(state, root);
    let mut markers: Vec<InflightMarkerRef> = state
        .promises
        .values()
        .filter(|promise| {
            promise.state == "pending"
                && promise
                    .tags
                    .get(crate::journal::TAG_MARKER)
                    .map(String::as_str)
                    == Some(crate::journal::MARKER_INFLIGHT)
        })
        .filter_map(|promise| {
            owners
                .iter()
                .find(|owner| marker_id_belongs_to(owner, &promise.id, "inflight"))
                .map(|owner| InflightMarkerRef {
                    child_id: owner.clone(),
                    marker_id: promise.id.clone(),
                })
        })
        .collect();
    markers.sort_by(|a, b| {
        a.child_id
            .cmp(&b.child_id)
            .then_with(|| a.marker_id.cmp(&b.marker_id))
    });
    markers.dedup();
    markers
}

fn initial_effect(state: &OriginState, root: &str) -> CancelEffect {
    let certainty = if !pending_inflight_markers(state, root).is_empty() {
        EffectCertainty::Unknown
    } else {
        EffectCertainty::None
    };
    CancelEffect {
        certainty,
        evidence: None,
    }
}

#[derive(Debug, Clone)]
struct ChildRef {
    id: String,
    detached: bool,
}

fn direct_children(state: &OriginState, parent: &str) -> Vec<ChildRef> {
    let mut children: Vec<ChildRef> = state
        .promises
        .values()
        .filter_map(|promise| {
            if promise.id == parent {
                return None;
            }
            if promise
                .tags
                .get(crate::protocol::TAG_PARENT)
                .map(String::as_str)
                != Some(parent)
            {
                return None;
            }
            // Internal markers carry a parent tag but are not child runs.
            if promise.tags.contains_key(crate::journal::TAG_VERSION)
                || promise.tags.contains_key(crate::journal::TAG_MARKER)
                || promise
                    .tags
                    .get(crate::protocol::TAG_EXTERNAL)
                    .map(String::as_str)
                    == Some("true")
            {
                return None;
            }
            Some(ChildRef {
                id: promise.id.clone(),
                detached: child_is_detached(parent, &promise.id, &promise.tags),
            })
        })
        .collect();
    children.sort_by(|a, b| a.id.cmp(&b.id));
    children
}

fn push_detached(
    detached: &mut Vec<CancelDetachedSummary>,
    truncated: &mut bool,
    child: CancelDetachedSummary,
) {
    if detached.len() < MAX_CANCEL_DETACHED_SUMMARIES {
        detached.push(child);
    } else {
        *truncated = true;
    }
}

fn merge_detached(
    detached: &mut Vec<CancelDetachedSummary>,
    truncated: &mut bool,
    descendants: Vec<CancelDetachedSummary>,
) {
    for child in descendants {
        push_detached(detached, truncated, child);
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_children(
    state: &mut OriginState,
    parent_id: &str,
    root_id: &str,
    root_cancel_id: &str,
    reason: &CancelReason,
    now: i64,
    cancel_pending: bool,
    visited: &mut HashSet<String>,
) -> (
    Vec<CancelChildSummary>,
    Vec<CancelDetachedSummary>,
    bool,
    bool,
) {
    let mut children = Vec::new();
    let mut detached = Vec::new();
    let mut children_truncated = false;
    let mut detached_truncated = false;

    for child in direct_children(state, parent_id) {
        // Parent tags are caller-supplied and can form a cycle back to the
        // root; each run is visited once.
        if !visited.insert(child.id.clone()) {
            continue;
        }
        let Some(child_promise) = state.promises.get(&child.id) else {
            continue;
        };
        let child_state = child_promise.state.clone();
        if child.detached {
            push_detached(
                &mut detached,
                &mut detached_truncated,
                CancelDetachedSummary {
                    id: child.id,
                    state: child_state,
                },
            );
            continue;
        }

        let mut summary = CancelChildSummary {
            id: child.id.clone(),
            state: child_state.clone(),
            canceled: false,
            cancel_id: None,
            stage: None,
        };

        if cancel_pending
            && child_state == "pending"
            && !state.cancellations.contains_key(&child.id)
        {
            let child_reason = reason.clone();
            let child_intent = intent_digest(&child.id, root_cancel_id, &child_reason);
            let child_lease = current_lease(state, &child.id);
            let child_effect = initial_effect(state, &child.id);
            let mut record = CancellationRecord {
                id: child.id.clone(),
                cancel_id: root_cancel_id.to_owned(),
                root_id: root_id.to_owned(),
                root_cancel_id: root_cancel_id.to_owned(),
                stage: STAGE_ACCEPTED.to_owned(),
                winner: WINNER_CANCELED.to_owned(),
                reason: child_reason.clone(),
                lease: child_lease,
                worker: None,
                effect: child_effect,
                children: Vec::new(),
                detached: Vec::new(),
                children_truncated: false,
                detached_truncated: false,
                accepted_at: now,
                worker_observed_at: None,
                acknowledged_at: None,
                reconciled_at: None,
                reconciliation: None,
                root_state: "pending".to_owned(),
                settled_at: None,
                intent_digest: child_intent,
                ack_digest: None,
                reconcile_digest: None,
            };
            crate::promises::settle_promise(
                state,
                &child.id,
                "rejected_canceled",
                crate::protocol::Value::default(),
                now,
                now,
            );
            crate::compensation::interrupt_for_cancellation(state, &child.id, now);
            record.root_state = state
                .promises
                .get(&child.id)
                .map(|promise| promise.state.clone())
                .unwrap_or_default();
            record.settled_at = state
                .promises
                .get(&child.id)
                .and_then(|promise| promise.settled_at);
            let (grandchildren, granddetached, child_ct, child_dt) = walk_children(
                state,
                &child.id,
                root_id,
                root_cancel_id,
                &child_reason,
                now,
                true,
                visited,
            );
            record.children = grandchildren;
            record.detached = granddetached.clone();
            record.children_truncated = child_ct;
            record.detached_truncated = child_dt;
            state.cancellations.insert(child.id.clone(), record);
            merge_detached(&mut detached, &mut detached_truncated, granddetached);
            summary.state = state
                .promises
                .get(&child.id)
                .map(|promise| promise.state.clone())
                .unwrap_or(child_state);
            summary.canceled = true;
            summary.cancel_id = Some(root_cancel_id.to_owned());
            summary.stage = Some(STAGE_ACCEPTED.to_owned());
        } else {
            if let Some(existing) = state.cancellations.get(&child.id) {
                summary.cancel_id = Some(existing.cancel_id.clone());
                summary.stage = Some(existing.stage.clone());
                summary.canceled = existing.winner == WINNER_CANCELED;
            }
            if cancel_pending {
                let (_, granddetached, _, _) = walk_children(
                    state,
                    &child.id,
                    root_id,
                    root_cancel_id,
                    reason,
                    now,
                    true,
                    visited,
                );
                merge_detached(&mut detached, &mut detached_truncated, granddetached);
            }
        }

        if children.len() < MAX_CANCEL_CHILD_SUMMARIES {
            children.push(summary);
        } else {
            children_truncated = true;
        }
    }

    (children, detached, children_truncated, detached_truncated)
}

fn record_response(
    kind: &str,
    corr_id: &str,
    record: &CancellationRecord,
    promise: &crate::protocol::Promise,
    created: Option<bool>,
) -> Vec<u8> {
    let mut data = serde_json::json!({
        "cancellation": record,
        "promise": promise,
    });
    if let Some(created) = created {
        data["created"] = serde_json::json!(created);
    }
    crate::protocol::response(kind, corr_id, 200, data)
}

pub fn handle_cancel_request(
    state: &mut OriginState,
    head: &RequestHead,
    data: &CancelRequestData,
    now: i64,
) -> Vec<u8> {
    let kind = "cancel.request";
    if data.reason.version != CANCEL_REASON_VERSION {
        return error(
            kind,
            &head.corr_id,
            400,
            CANCEL_UNSUPPORTED_REASON_VERSION_CODE,
            "unsupported cancellation reason version",
        );
    }

    let reason = CancelReason {
        version: data.reason.version,
        code: data.reason.code.clone(),
        detail: data.reason.detail.clone(),
        requester: non_empty(data.requester.clone()),
        requester_authenticated: false,
        requested_at: now,
    };

    if let Some(existing) = state.cancellations.get(&data.id).cloned() {
        if existing.cancel_id == data.cancel_id {
            if existing.intent_digest == intent_digest(&data.id, &data.cancel_id, &reason) {
                let promise = state.promises[&data.id].to_promise();
                return record_response(kind, &head.corr_id, &existing, &promise, Some(false));
            }
            return error_with_record(
                kind,
                &head.corr_id,
                409,
                CANCEL_INTENT_CONFLICT_CODE,
                "cancel id was already used with a different intent",
                &existing,
            );
        }
        let promise = state.promises[&data.id].to_promise();
        return record_response(kind, &head.corr_id, &existing, &promise, Some(false));
    }

    let Some(existing_promise) = state.promises.get(&data.id) else {
        return error(
            kind,
            &head.corr_id,
            404,
            CANCEL_NOT_FOUND_CODE,
            "run not found",
        );
    };
    let was_pending = existing_promise.is_pending();
    let winner = if was_pending {
        WINNER_CANCELED
    } else {
        WINNER_COMPLETED_BEFORE_CANCEL
    };
    let lease = if was_pending {
        current_lease(state, &data.id)
    } else {
        None
    };
    let effect = initial_effect(state, &data.id);
    let intent = intent_digest(&data.id, &data.cancel_id, &reason);
    let mut record = CancellationRecord {
        id: data.id.clone(),
        cancel_id: data.cancel_id.clone(),
        root_id: data.id.clone(),
        root_cancel_id: data.cancel_id.clone(),
        stage: STAGE_ACCEPTED.to_owned(),
        winner: winner.to_owned(),
        reason: reason.clone(),
        lease,
        worker: None,
        effect,
        children: Vec::new(),
        detached: Vec::new(),
        children_truncated: false,
        detached_truncated: false,
        accepted_at: now,
        worker_observed_at: None,
        acknowledged_at: None,
        reconciled_at: None,
        reconciliation: None,
        root_state: existing_promise.state.clone(),
        settled_at: existing_promise.settled_at,
        intent_digest: intent,
        ack_digest: None,
        reconcile_digest: None,
    };

    if was_pending {
        crate::promises::settle_promise(
            state,
            &data.id,
            "rejected_canceled",
            crate::protocol::Value::default(),
            now,
            now,
        );
        crate::compensation::interrupt_for_cancellation(state, &data.id, now);
    }
    record.root_state = state
        .promises
        .get(&data.id)
        .map(|promise| promise.state.clone())
        .unwrap_or_else(|| record.root_state.clone());
    record.settled_at = state
        .promises
        .get(&data.id)
        .and_then(|promise| promise.settled_at);

    let (children, detached, children_truncated, detached_truncated) = walk_children(
        state,
        &data.id,
        &data.id,
        &data.cancel_id,
        &reason,
        now,
        was_pending,
        &mut HashSet::from([data.id.clone()]),
    );
    record.children = children;
    record.detached = detached;
    record.children_truncated = children_truncated;
    record.detached_truncated = detached_truncated;

    state.cancellations.insert(data.id.clone(), record.clone());
    let promise = state.promises[&data.id].to_promise();
    record_response(kind, &head.corr_id, &record, &promise, Some(true))
}

pub fn handle_cancel_get(
    state: &OriginState,
    head: &RequestHead,
    data: &CancelGetData,
    _now: i64,
) -> Vec<u8> {
    let kind = "cancel.get";
    let Some(record) = state.cancellations.get(&data.id) else {
        return error(
            kind,
            &head.corr_id,
            404,
            CANCEL_NOT_FOUND_CODE,
            "cancellation not found",
        );
    };
    let Some(promise) = state.promises.get(&data.id) else {
        return error(
            kind,
            &head.corr_id,
            404,
            CANCEL_NOT_FOUND_CODE,
            "run not found",
        );
    };
    record_response(kind, &head.corr_id, record, &promise.to_promise(), None)
}

pub fn handle_cancel_ack(
    state: &mut OriginState,
    head: &RequestHead,
    data: &CancelAckData,
    now: i64,
) -> Vec<u8> {
    let kind = "cancel.ack";
    if !state.cancellations.contains_key(&data.id) {
        return error(
            kind,
            &head.corr_id,
            404,
            CANCEL_NOT_FOUND_CODE,
            "cancellation not found",
        );
    }
    let effect = CancelEffect {
        certainty: data.effect.certainty,
        evidence: non_empty(data.effect.evidence.clone()),
    };
    let cleanup = CancelCleanup {
        outcome: data.cleanup.outcome,
    };
    let digest = ack_digest(&data.pid, data.version, &effect, &cleanup);
    let record = {
        let record = state.cancellations.get_mut(&data.id).unwrap();
        let Some(lease) = record.lease.clone() else {
            return error(
                kind,
                &head.corr_id,
                409,
                CANCEL_NOT_ACQUIRED_CODE,
                "run was never acquired, so no lease holder can acknowledge",
            );
        };
        if lease.pid != data.pid || lease.version != data.version {
            return error_with_record(
                kind,
                &head.corr_id,
                409,
                CANCEL_LEASE_HOLDER_MISMATCH_CODE,
                "only the recorded lease holder may acknowledge",
                record,
            );
        }
        if let Some(existing) = record.ack_digest.as_ref() {
            if existing != &digest {
                return error_with_record(
                    kind,
                    &head.corr_id,
                    409,
                    CANCEL_ACK_CONFLICT_CODE,
                    "cancellation was already acknowledged with a different body",
                    record,
                );
            }
            record.clone()
        } else {
            record.worker = Some(CancelWorkerAck {
                pid: data.pid.clone(),
                version: data.version,
                effect: effect.clone(),
                cleanup,
                acknowledged_at: now,
            });
            record.ack_digest = Some(digest);
            // A reconciliation is the authoritative effect; a late worker
            // acknowledgement is recorded but does not overwrite it.
            if record.reconciliation.is_none() {
                record.effect = effect;
            }
            if record.stage == STAGE_ACCEPTED || record.stage == STAGE_WORKER_OBSERVED {
                record.stage = STAGE_ACKNOWLEDGED.to_owned();
            }
            record.acknowledged_at = Some(now);
            record.clone()
        }
    };
    let promise = state.promises[&data.id].to_promise();
    record_response(kind, &head.corr_id, &record, &promise, None)
}

pub fn handle_cancel_reconcile(
    state: &mut OriginState,
    head: &RequestHead,
    data: &CancelReconcileData,
    now: i64,
) -> Vec<u8> {
    let kind = "cancel.reconcile";
    if !state.cancellations.contains_key(&data.id) {
        return error(
            kind,
            &head.corr_id,
            404,
            CANCEL_NOT_FOUND_CODE,
            "cancellation not found",
        );
    }
    let digest = reconcile_digest(data.outcome, &data.evidence);
    let record = {
        let record = state.cancellations.get_mut(&data.id).unwrap();
        if let Some(existing) = record.reconcile_digest.as_ref() {
            if existing != &digest {
                return error_with_record(
                    kind,
                    &head.corr_id,
                    409,
                    CANCEL_RECONCILE_CONFLICT_CODE,
                    "cancellation was already reconciled with a different body",
                    record,
                );
            }
            record.clone()
        } else {
            let certainty = match data.outcome {
                ReconcileOutcome::NoEffect => EffectCertainty::None,
                ReconcileOutcome::EffectKept | ReconcileOutcome::EffectReverted => {
                    EffectCertainty::Completed
                }
            };
            record.effect = CancelEffect {
                certainty,
                evidence: Some(data.evidence.clone()),
            };
            record.reconciliation = Some(CancelReconciliation {
                outcome: data.outcome,
                evidence: data.evidence.clone(),
                reconciled_at: now,
            });
            record.reconcile_digest = Some(digest);
            record.stage = STAGE_RECONCILED.to_owned();
            record.reconciled_at = Some(now);
            record.clone()
        }
    };
    let promise = state.promises[&data.id].to_promise();
    record_response(kind, &head.corr_id, &record, &promise, None)
}

/// Adds a cancellation notice for every canceled run named by a heartbeat and
/// advances the recorded lease holder's stage to `worker_observed`.
pub fn heartbeat_notices(
    state: &mut OriginState,
    pid: &str,
    items: &[(String, i32)],
    now: i64,
) -> Vec<CancellationNotice> {
    let mut notices = Vec::new();
    for (id, version) in items {
        let Some(record) = state
            .cancellations
            .get_mut(id)
            .filter(|record| record.winner == WINNER_CANCELED)
        else {
            continue;
        };
        let is_holder = record
            .lease
            .as_ref()
            .is_some_and(|lease| lease.pid == pid && lease.version == *version);
        if is_holder && record.stage == STAGE_ACCEPTED {
            record.stage = STAGE_WORKER_OBSERVED.to_owned();
            record.worker_observed_at = Some(now);
        }
        notices.push(CancellationNotice {
            id: record.id.clone(),
            cancel_id: record.cancel_id.clone(),
            stage: record.stage.clone(),
            reason: record.reason.clone(),
            lease: record.lease.clone(),
            effect: record.effect.clone(),
            accepted_at: record.accepted_at,
            worker_observed_at: record.worker_observed_at,
        });
    }
    notices
}
