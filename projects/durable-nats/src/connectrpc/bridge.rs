/// Translation helpers between the Connect-RPC proto types and the internal
/// JSON wire-format types (`RawRequest` / `OriginState`).
///
/// The internal state machine works exclusively through `handler::dispatch`,
/// which takes a `RawRequest` (JSON envelope) and a mutable `OriginState`.
/// This module builds those envelopes from proto requests and parses the
/// resulting JSON responses back into proto responses.
use std::collections::HashMap;

use serde_json::value::RawValue;

use crate::protocol::{new_corr_id, RawRequest, RequestHead, VERSION};

use super::proto::durable_nats::v1::{
    CancelChildSummary as ProtoCancelChildSummary, CancelCleanup as ProtoCancelCleanup,
    CancelDetachedSummary as ProtoCancelDetachedSummary, CancelEffect as ProtoCancelEffect,
    CancelLease as ProtoCancelLease, CancelReason as ProtoCancelReason,
    CancelReconciliation as ProtoCancelReconciliation, CancelWorkerAck as ProtoCancelWorkerAck,
    CancellationNotice as ProtoCancellationNotice, CancellationRecord as ProtoCancellationRecord,
    CompensationAction as ProtoCompensationAction,
    CompensationActionReport as ProtoCompensationActionReport,
    CompensationFailure as ProtoCompensationFailure, CompensationRecord as ProtoCompensationRecord,
    NeedsIntervention as ProtoNeedsIntervention, Promise, PromiseServiceGetResponse, Schedule,
    SignalDelivery, SignalReceipt, Task, Value,
};

// ---- Envelope builders ----

/// Wraps a serializable data payload into a `RawRequest` ready for dispatch.
pub(crate) fn make_req(
    kind: &str,
    origin: &str,
    data: impl serde::Serialize,
) -> anyhow::Result<RawRequest> {
    let data_str = serde_json::to_string(&data)?;
    Ok(RawRequest {
        kind: kind.to_owned(),
        head: RequestHead {
            corr_id: new_corr_id(),
            version: VERSION.to_owned(),
            origin: origin.to_owned(),
            debug_time: None,
        },
        data: RawValue::from_string(data_str)?,
    })
}

// ---- Status extraction ----

/// Extracts the numeric `head.status` from a raw JSON response byte slice.
pub(crate) fn extract_status(raw: &[u8]) -> i32 {
    serde_json::from_slice::<serde_json::Value>(raw)
        .ok()
        .and_then(|v| v["head"]["status"].as_i64())
        .map(|s| s as i32)
        .unwrap_or(500)
}

/// Extracts an arbitrary data sub-key from a raw JSON response byte slice.
pub(crate) fn extract_data<T: serde::de::DeserializeOwned>(raw: &[u8], key: &str) -> Option<T> {
    let v: serde_json::Value = serde_json::from_slice(raw).ok()?;
    serde_json::from_value(v["data"][key].clone()).ok()
}

/// Extracts the human-readable error string that internal handlers place in
/// `data` (e.g. "not found", "conflict"), falling back to the operation name.
pub(crate) fn extract_error_message(raw: &[u8], fallback: &str) -> String {
    serde_json::from_slice::<serde_json::Value>(raw)
        .ok()
        .and_then(|v| {
            let data = v.get("data")?;
            if let Some(message) = data.as_str() {
                return Some(format!("{}: {}", fallback, message));
            }
            let code = data.get("code").and_then(|c| c.as_str());
            let message = data.get("message").and_then(|m| m.as_str())?;
            Some(match code {
                Some(code) => format!("{}: {}: {}", fallback, code, message),
                None => format!("{}: {}", fallback, message),
            })
        })
        .unwrap_or_else(|| fallback.to_owned())
}

/// Extracts `data.promise` as a proto Promise, when present.
pub(crate) fn extract_promise(raw: &[u8]) -> Option<Promise> {
    let v: serde_json::Value = extract_data(raw, "promise")?;
    let sp: crate::store::StoredPromise = serde_json::from_value(v).ok()?;
    Some(stored_promise_to_proto(&sp))
}

/// Extracts `data.preload` as proto Promises; absent or malformed items are dropped.
pub(crate) fn extract_preload(raw: &[u8]) -> Vec<Promise> {
    let items: Option<Vec<serde_json::Value>> = extract_data(raw, "preload");
    items
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| {
            let sp: crate::store::StoredPromise = serde_json::from_value(v).ok()?;
            Some(stored_promise_to_proto(&sp))
        })
        .collect()
}

pub(crate) fn promise_get_response(raw: &[u8]) -> serde_json::Result<PromiseServiceGetResponse> {
    #[derive(serde::Deserialize)]
    struct Reply {
        data: Data,
    }
    #[derive(serde::Deserialize)]
    struct Data {
        promise: StoredPromise,
        #[serde(default, rename = "journalTail")]
        journal_tail: Vec<StoredPromise>,
        #[serde(default, rename = "journalComplete")]
        journal_complete: bool,
    }

    // Dropping a malformed tail entry would turn a corrupt reply into a gap.
    let Reply { data } = serde_json::from_slice(raw)?;
    Ok(PromiseServiceGetResponse {
        promise: buffa::MessageField::some(stored_promise_to_proto(&data.promise)),
        journal_tail: data
            .journal_tail
            .iter()
            .map(stored_promise_to_proto)
            .collect(),
        journal_complete: data.journal_complete,
        ..Default::default()
    })
}

/// Extracts `data.promises` as proto Promises; absent or malformed items are dropped.
pub(crate) fn extract_promises(raw: &[u8]) -> Vec<Promise> {
    let items: Option<Vec<serde_json::Value>> = extract_data(raw, "promises");
    items
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| {
            let sp: crate::store::StoredPromise = serde_json::from_value(v).ok()?;
            Some(stored_promise_to_proto(&sp))
        })
        .collect()
}

/// Extracts `data.tasks` as proto Tasks; absent or malformed items are dropped.
pub(crate) fn extract_tasks(raw: &[u8]) -> Vec<Task> {
    let items: Option<Vec<serde_json::Value>> = extract_data(raw, "tasks");
    items
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| {
            let st: crate::store::StoredTask = serde_json::from_value(v).ok()?;
            Some(stored_task_to_proto(&st))
        })
        .collect()
}

/// Extracts `data.schedules` as proto Schedules; absent or malformed items are dropped.
pub(crate) fn extract_schedules(raw: &[u8]) -> Vec<Schedule> {
    let items: Option<Vec<serde_json::Value>> = extract_data(raw, "schedules");
    items
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| {
            let ss: crate::store::StoredSchedule = serde_json::from_value(v).ok()?;
            Some(stored_schedule_to_proto(&ss))
        })
        .collect()
}

/// Extracts `data.cursor` as a plain string, when present.
pub(crate) fn extract_cursor(raw: &[u8]) -> Option<String> {
    extract_data(raw, "cursor")
}

pub(crate) fn extract_inventory_token(raw: &[u8]) -> Option<String> {
    extract_data(raw, "inventoryToken")
}

pub(crate) fn extract_inventory_revision(raw: &[u8]) -> u64 {
    extract_data(raw, "inventoryRevision").unwrap_or_default()
}

pub(crate) fn extract_inventory_count(raw: &[u8]) -> u64 {
    extract_data(raw, "inventoryCount").unwrap_or_default()
}

pub(crate) fn extract_inventory_complete(raw: &[u8]) -> bool {
    extract_data(raw, "inventoryComplete").unwrap_or(false)
}

// ---- Value conversion ----

use crate::protocol::Value as ProtoValue;

pub(crate) fn proto_to_internal_value(v: Option<Value>) -> ProtoValue {
    match v {
        None => ProtoValue::default(),
        Some(cv) => ProtoValue {
            headers: if cv.headers.is_empty() {
                None
            } else {
                Some(cv.headers.into_iter().collect())
            },
            data: if cv.data.is_empty() {
                None
            } else {
                Some(cv.data)
            },
        },
    }
}

pub(crate) fn internal_to_proto_value(v: &ProtoValue) -> Value {
    Value {
        headers: v.headers.clone().unwrap_or_default().into_iter().collect(),
        data: v.data.clone().unwrap_or_default(),
        ..Default::default()
    }
}

// ---- Promise conversion ----

// ---- Signal inbox conversion ----

pub(crate) fn signal_receipt_to_proto(receipt: &crate::protocol::SignalReceipt) -> SignalReceipt {
    SignalReceipt {
        inbox: receipt.inbox.clone(),
        signal: receipt.signal.clone(),
        message_id: receipt.message_id.clone(),
        sequence: receipt.sequence,
        state: receipt.state.clone(),
        payload_hash: receipt.payload_hash.clone(),
        timeout_at: receipt.timeout_at,
        accepted_at: receipt.accepted_at,
        delivered_at: receipt.delivered_at,
        delivery_count: receipt.delivery_count,
        generation: receipt.generation,
        ..Default::default()
    }
}

pub(crate) fn signal_delivery_to_proto(
    receipt: &crate::protocol::SignalReceipt,
    payload: &crate::protocol::Value,
) -> SignalDelivery {
    SignalDelivery {
        receipt: buffa::MessageField::some(signal_receipt_to_proto(receipt)),
        payload: buffa::MessageField::some(internal_to_proto_value(payload)),
        ..Default::default()
    }
}

// ---- Cancellation conversion ----

pub(crate) fn cancellation_to_proto(
    record: &crate::store::CancellationRecord,
) -> ProtoCancellationRecord {
    ProtoCancellationRecord {
        id: record.id.clone(),
        cancel_id: record.cancel_id.clone(),
        root_id: record.root_id.clone(),
        root_cancel_id: record.root_cancel_id.clone(),
        stage: record.stage.clone(),
        winner: record.winner.clone(),
        reason: buffa::MessageField::some(ProtoCancelReason {
            version: record.reason.version,
            code: record.reason.code.clone(),
            detail: record.reason.detail.clone(),
            requester: record.reason.requester.clone(),
            requester_authenticated: record.reason.requester_authenticated,
            requested_at: record.reason.requested_at,
            ..Default::default()
        }),
        lease: buffa::MessageField::from(record.lease.as_ref().map(|lease| ProtoCancelLease {
            pid: lease.pid.clone(),
            version: lease.version,
            ..Default::default()
        })),
        worker: buffa::MessageField::from(record.worker.as_ref().map(|worker| {
            ProtoCancelWorkerAck {
                pid: worker.pid.clone(),
                version: worker.version,
                effect: buffa::MessageField::some(cancel_effect_to_proto(&worker.effect)),
                cleanup: buffa::MessageField::some(ProtoCancelCleanup {
                    outcome: worker.cleanup.outcome.as_str().to_owned(),
                    ..Default::default()
                }),
                acknowledged_at: worker.acknowledged_at,
                ..Default::default()
            }
        })),
        effect: buffa::MessageField::some(cancel_effect_to_proto(&record.effect)),
        children: record
            .children
            .iter()
            .map(|child| ProtoCancelChildSummary {
                id: child.id.clone(),
                state: child.state.clone(),
                canceled: child.canceled,
                cancel_id: child.cancel_id.clone(),
                stage: child.stage.clone(),
                ..Default::default()
            })
            .collect(),
        detached: record
            .detached
            .iter()
            .map(|child| ProtoCancelDetachedSummary {
                id: child.id.clone(),
                state: child.state.clone(),
                ..Default::default()
            })
            .collect(),
        children_truncated: record.children_truncated,
        detached_truncated: record.detached_truncated,
        accepted_at: record.accepted_at,
        worker_observed_at: record.worker_observed_at,
        acknowledged_at: record.acknowledged_at,
        reconciled_at: record.reconciled_at,
        reconciliation: buffa::MessageField::from(record.reconciliation.as_ref().map(
            |reconciliation| ProtoCancelReconciliation {
                outcome: reconciliation.outcome.as_str().to_owned(),
                evidence: reconciliation.evidence.clone(),
                reconciled_at: reconciliation.reconciled_at,
                ..Default::default()
            },
        )),
        root_state: record.root_state.clone(),
        settled_at: record.settled_at,
        intent_digest: record.intent_digest.clone(),
        ack_digest: record.ack_digest.clone(),
        reconcile_digest: record.reconcile_digest.clone(),
        ..Default::default()
    }
}

fn cancel_effect_to_proto(effect: &crate::store::CancelEffect) -> ProtoCancelEffect {
    ProtoCancelEffect {
        certainty: effect.certainty.as_str().to_owned(),
        evidence: effect.evidence.clone(),
        ..Default::default()
    }
}

pub(crate) fn cancellation_notice_to_proto(
    notice: &crate::store::CancellationNotice,
) -> ProtoCancellationNotice {
    ProtoCancellationNotice {
        id: notice.id.clone(),
        cancel_id: notice.cancel_id.clone(),
        stage: notice.stage.clone(),
        reason: buffa::MessageField::some(ProtoCancelReason {
            version: notice.reason.version,
            code: notice.reason.code.clone(),
            detail: notice.reason.detail.clone(),
            requester: notice.reason.requester.clone(),
            requester_authenticated: notice.reason.requester_authenticated,
            requested_at: notice.reason.requested_at,
            ..Default::default()
        }),
        lease: buffa::MessageField::from(notice.lease.as_ref().map(|lease| ProtoCancelLease {
            pid: lease.pid.clone(),
            version: lease.version,
            ..Default::default()
        })),
        effect: buffa::MessageField::some(cancel_effect_to_proto(&notice.effect)),
        accepted_at: notice.accepted_at,
        worker_observed_at: notice.worker_observed_at,
        ..Default::default()
    }
}

// ---- Compensation conversion ----

fn compensation_failure_to_proto(
    failure: &crate::store::CompensationFailure,
) -> ProtoCompensationFailure {
    ProtoCompensationFailure {
        child_id: failure.child_id.clone(),
        value: buffa::MessageField::some(internal_to_proto_value(&failure.value)),
        ..Default::default()
    }
}

fn optional_compensation_failure_to_proto(
    failure: Option<&crate::store::CompensationFailure>,
) -> buffa::MessageField<ProtoCompensationFailure> {
    buffa::MessageField::from(failure.map(compensation_failure_to_proto))
}

fn compensation_action_report_to_proto(
    report: &crate::store::CompensationActionReport,
) -> ProtoCompensationActionReport {
    ProtoCompensationActionReport {
        outcome: report.outcome.clone(),
        failure: optional_compensation_failure_to_proto(report.failure.as_ref()),
        evidence: report.evidence.clone(),
        pid: report.pid.clone(),
        version: report.version,
        reported_at: report.reported_at,
        ..Default::default()
    }
}

fn compensation_action_to_proto(
    action: &crate::store::CompensationActionRecord,
) -> ProtoCompensationAction {
    ProtoCompensationAction {
        action_id: action.action_id.clone(),
        target_child_id: action.target_child_id.clone(),
        compensation_child_id: action.compensation_child_id.clone(),
        declaration_index: action.declaration_index,
        order: action.order,
        group: action.group.clone(),
        state: action.state.clone(),
        outcome: action.outcome.clone(),
        failure: optional_compensation_failure_to_proto(action.failure.as_ref()),
        evidence: action.evidence.clone(),
        started: action.started,
        reports: action
            .reports
            .iter()
            .map(compensation_action_report_to_proto)
            .collect(),
        reported_at: action.reported_at,
        external_wait_id: action.external_wait_id.clone(),
        wait_reason: action.wait_reason.clone(),
        allowed_resolutions: action.allowed_resolutions.clone(),
        ..Default::default()
    }
}

fn needs_intervention_to_proto(
    intervention: &crate::store::NeedsIntervention,
) -> ProtoNeedsIntervention {
    ProtoNeedsIntervention {
        action_id: intervention.action_id.clone(),
        failure: buffa::MessageField::some(compensation_failure_to_proto(&intervention.failure)),
        evidence: intervention.evidence.clone(),
        allowed_resolutions: intervention.allowed_resolutions.clone(),
        external_wait_id: intervention.external_wait_id.clone(),
        status: intervention.status.clone(),
        opened_at: intervention.opened_at,
        resolution: intervention.resolution.clone(),
        resolution_evidence: intervention.resolution_evidence.clone(),
        resolved_at: intervention.resolved_at,
        intent_digest: intervention.intent_digest.clone(),
        resolution_digest: intervention.resolution_digest.clone(),
        ..Default::default()
    }
}

pub(crate) fn compensation_to_proto(
    record: &crate::store::CompensationRecord,
) -> ProtoCompensationRecord {
    let mut interventions: Vec<ProtoNeedsIntervention> = record
        .interventions
        .iter()
        .map(needs_intervention_to_proto)
        .collect();
    if interventions.is_empty() {
        if let Some(intervention) = record.intervention.as_ref() {
            interventions.push(needs_intervention_to_proto(intervention));
        }
    }
    ProtoCompensationRecord {
        version: record.version,
        id: record.id.clone(),
        phase: record.phase.clone(),
        outcome: record.outcome.clone(),
        original_failure: buffa::MessageField::some(compensation_failure_to_proto(
            &record.original_failure,
        )),
        actions: record
            .actions
            .iter()
            .map(compensation_action_to_proto)
            .collect(),
        intervention: buffa::MessageField::from(
            record
                .intervention
                .as_ref()
                .map(needs_intervention_to_proto),
        ),
        blocking_action_id: record.blocking_action_id.clone(),
        external_wait_id: record.external_wait_id.clone(),
        wait_reason: record.wait_reason.clone(),
        intent_digest: record.intent_digest.clone(),
        created_at: record.created_at,
        updated_at: record.updated_at,
        terminal_at: record.terminal_at,
        root_state: record.root_state.clone(),
        settled_at: record.settled_at,
        interventions,
        ..Default::default()
    }
}

use crate::constants::TAG_ARCHIVE;
use crate::store::StoredPromise;

pub fn stored_promise_to_proto(p: &StoredPromise) -> Promise {
    Promise {
        id: p.id.clone(),
        state: p.state.clone(),
        param: buffa::MessageField::some(internal_to_proto_value(&p.param)),
        value: buffa::MessageField::some(internal_to_proto_value(&p.value)),
        tags: p
            .tags
            .iter()
            .filter(|(key, _)| key.as_str() != TAG_ARCHIVE)
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        timeout_at: p.timeout_at,
        created_at: p.created_at,
        settled_at: p.settled_at,
        settlement_seq: p.settlement_seq,
        ..Default::default()
    }
}

// ---- Task conversion ----

use crate::store::StoredTask;

pub fn stored_task_to_proto(t: &StoredTask) -> Task {
    Task {
        id: t.id.clone(),
        state: t.state.clone(),
        version: t.version,
        resumes: t.resumes.clone(),
        ttl: t.ttl,
        pid: t.pid.clone(),
        attempt: t.attempt,
        attempt_count: t.attempt_count,
        policy_id: t.policy_id.as_ref().map(|p| p.as_str().to_owned()),
        failure_class: t.failure_class.map(|c| c.as_str().to_owned()),
        next_retry_at: t.next_retry_at,
        parked: buffa::MessageField::from(t.parked.as_ref().map(|parked| {
            super::proto::durable_nats::v1::TaskParking {
                reason: parked.reason.as_str().to_owned(),
                function: parked.function.clone(),
                version: parked.version.clone(),
                subject: parked.subject.clone(),
                dispatch_count: parked.dispatch_count,
                last_dispatch_at: parked.last_dispatch_at,
                ..Default::default()
            }
        })),
        ..Default::default()
    }
}

// ---- Schedule conversion ----

use crate::store::StoredSchedule;

pub fn stored_schedule_to_proto(s: &StoredSchedule) -> Schedule {
    Schedule {
        id: s.id.clone(),
        cron: s.cron.clone(),
        promise_id: s.promise_id.clone(),
        promise_timeout: s.promise_timeout,
        promise_param: buffa::MessageField::some(internal_to_proto_value(&s.promise_param)),
        promise_tags: s.promise_tags.clone().into_iter().collect(),
        created_at: s.created_at,
        next_run_at: s.next_run_at,
        last_run_at: s.last_run_at,
        ..Default::default()
    }
}

// ---- Tags ----

pub(crate) fn proto_to_internal_tags(
    map: impl IntoIterator<Item = (String, String)>,
) -> crate::protocol::Tags {
    crate::protocol::Tags(map.into_iter().collect::<HashMap<String, String>>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn promise_get_preserves_the_whole_journal_tail_or_fails() {
        let promise = json!({
            "id": "root/9", "state": "pending", "param": {}, "value": {},
            "tags": {}, "timeoutAt": 0, "createdAt": 1
        });
        let mut reply = json!({"data": {"promise": promise}});
        let decode = |v: &serde_json::Value| promise_get_response(&serde_json::to_vec(v).unwrap());
        assert!(decode(&reply).unwrap().journal_tail.is_empty());

        let mut child = promise.clone();
        child["id"] = json!("root/10");
        child["tags"] = json!({"workflow:parent": "root"});
        reply["data"]["journalTail"] = json!([child]);
        reply["data"]["journalComplete"] = json!(true);
        let batch = decode(&reply).unwrap();
        assert_eq!(batch.promise.as_option().unwrap().id, "root/9");
        assert_eq!(batch.journal_tail.len(), 1);
        assert_eq!(batch.journal_tail[0].id, "root/10");
        assert_eq!(batch.journal_tail[0].tags["workflow:parent"], "root");
        assert!(batch.journal_complete);

        for malformed in [json!([child, null]), json!([{}]), json!({}), json!(null)] {
            reply["data"]["journalTail"] = malformed;
            assert!(decode(&reply).is_err());
        }
    }

    #[test]
    fn promise_proto_hides_archive_reference_tags() {
        let promise: StoredPromise = serde_json::from_value(json!({
            "id": "run",
            "state": "resolved",
            "param": {},
            "value": {},
            "tags": {"workflow:archive": "opaque", "workflow:target": "nats://worker"},
            "timeoutAt": 0,
            "createdAt": 1,
            "settledAt": 2
        }))
        .unwrap();
        let proto = stored_promise_to_proto(&promise);
        assert!(!proto.tags.contains_key("workflow:archive"));
        assert_eq!(proto.tags["workflow:target"], "nats://worker");
    }

    #[test]
    fn cancellation_record_proto_keeps_ack_and_reconcile_digests() {
        let record: crate::store::CancellationRecord = serde_json::from_value(json!({
            "id": "root",
            "cancelId": "cancel-1",
            "rootId": "root",
            "rootCancelId": "cancel-1",
            "stage": "reconciled",
            "winner": "canceled",
            "reason": {
                "version": 1,
                "code": "stop",
                "detail": "",
                "requesterAuthenticated": false,
                "requestedAt": 1
            },
            "effect": {"certainty": "none"},
            "children": [],
            "detached": [],
            "acceptedAt": 1,
            "rootState": "rejected_canceled",
            "intentDigest": "intent",
            "ackDigest": "ack-digest",
            "reconcileDigest": "reconcile-digest"
        }))
        .unwrap();

        let proto = cancellation_to_proto(&record);

        assert_eq!(proto.ack_digest.as_deref(), Some("ack-digest"));
        assert_eq!(proto.reconcile_digest.as_deref(), Some("reconcile-digest"));
    }
}
