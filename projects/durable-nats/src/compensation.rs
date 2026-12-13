//! Durable run compensation.
//!
//! The engine retains a declared compensation plan, action outcomes, and
//! intervention state. It never executes or infers application undo logic:
//! SDK workers run actions as ordinary recorded children and report their
//! outcomes through this module's leased operations.

use sha2::{Digest, Sha256};

use crate::protocol::{
    CompensationActionOutcome, CompensationBeginData, CompensationFailureInput,
    CompensationGetData, CompensationOpenInterventionData, CompensationReportActionData,
    CompensationResolveData, RequestHead, Value, COMPENSATION_ACTION_CONFLICT_CODE,
    COMPENSATION_ACTION_NOT_FOUND_CODE, COMPENSATION_CLOSED_CODE,
    COMPENSATION_INTERVENTION_CONFLICT_CODE, COMPENSATION_INVALID_RESOLUTION_CODE,
    COMPENSATION_NOT_FOUND_CODE, COMPENSATION_OPEN_CODE, COMPENSATION_PLAN_CONFLICT_CODE,
    COMPENSATION_RECORD_VERSION, COMPENSATION_RESOLUTION_CONFLICT_CODE,
    COMPENSATION_RUN_NOT_PENDING_CODE, COMPENSATION_UNSUPPORTED_VERSION_CODE,
};
use crate::store::{
    CompensationActionRecord, CompensationActionReport, CompensationFailure, CompensationRecord,
    NeedsIntervention, OriginState,
};

pub const PHASE_DECLARED: &str = "declared";
pub const PHASE_RUNNING: &str = "running";
pub const PHASE_WAITING: &str = "waiting";
pub const PHASE_NEEDS_INTERVENTION: &str = "needs_intervention";
pub const PHASE_COMPLETED: &str = "completed";
pub const PHASE_COMPENSATION_FAILED: &str = "compensation_failed";
pub const PHASE_INTERRUPTED: &str = "interrupted";

pub const OUTCOME_COMPLETED: &str = "completed";
pub const OUTCOME_COMPENSATION_FAILED: &str = "compensation_failed";
pub const OUTCOME_INTERRUPTED: &str = "interrupted";

const ACTION_NOT_STARTED: &str = "not_started";
const ACTION_IN_PROGRESS: &str = "in_progress";
const ACTION_COMPLETED: &str = "completed";
const ACTION_FAILED: &str = "failed";
const ACTION_UNKNOWN: &str = "unknown";

const INTERVENTION_OPEN: &str = "open";
const INTERVENTION_RESOLVED: &str = "resolved";

const DEFAULT_ALLOWED_RESOLUTIONS: &[&str] = &["mark_completed", "mark_failed", "retry"];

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
    record: &CompensationRecord,
) -> Vec<u8> {
    crate::protocol::response(
        kind,
        corr_id,
        status,
        serde_json::json!({
            "code": code,
            "message": message,
            "compensation": record,
        }),
    )
}

fn record_response(
    kind: &str,
    corr_id: &str,
    record: &CompensationRecord,
    promise: &crate::protocol::Promise,
    created: Option<bool>,
) -> Vec<u8> {
    let mut data = serde_json::json!({
        "compensation": record,
        "promise": promise,
    });
    if let Some(created) = created {
        data["created"] = serde_json::json!(created);
    }
    crate::protocol::response(kind, corr_id, 200, data)
}

fn non_empty(value: String) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

fn update_part(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value.as_bytes());
}

fn update_value(hasher: &mut Sha256, value: &Value) {
    update_part(hasher, value.data.as_deref().unwrap_or(""));
    let mut headers: Vec<_> = value
        .headers
        .as_ref()
        .map(|headers| headers.iter().collect())
        .unwrap_or_default();
    headers.sort_by_key(|(left, _)| *left);
    for (key, value) in headers {
        update_part(hasher, key);
        update_part(hasher, value);
    }
}

fn failure_from_input(input: &CompensationFailureInput) -> CompensationFailure {
    CompensationFailure {
        child_id: non_empty(input.child_id.clone()),
        value: input.value.clone(),
    }
}

fn failure_is_present(failure: &CompensationFailure) -> bool {
    failure.child_id.is_some()
        || failure.value.data.is_some()
        || failure
            .value
            .headers
            .as_ref()
            .is_some_and(|headers| !headers.is_empty())
}

fn begin_intent_digest(
    id: &str,
    record_version: u32,
    original_failure: &CompensationFailure,
    actions: &[CompensationActionRecord],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"compensation-begin-v1\0");
    update_part(&mut hasher, id);
    update_part(&mut hasher, &record_version.to_string());
    update_part(
        &mut hasher,
        original_failure.child_id.as_deref().unwrap_or(""),
    );
    update_value(&mut hasher, &original_failure.value);
    for action in actions {
        update_part(&mut hasher, &action.action_id);
        update_part(&mut hasher, &action.target_child_id);
        update_part(&mut hasher, &action.declaration_index.to_string());
        update_part(&mut hasher, &action.order.to_string());
        update_part(&mut hasher, action.group.as_deref().unwrap_or(""));
        update_part(&mut hasher, &action.compensation_child_id);
    }
    format!("{:x}", hasher.finalize())
}

fn intervention_digest(
    action_id: &str,
    failure: &CompensationFailure,
    evidence: Option<&str>,
    allowed_resolutions: &[String],
    external_wait_id: Option<&str>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"compensation-intervention-v1\0");
    update_part(&mut hasher, action_id);
    update_part(&mut hasher, failure.child_id.as_deref().unwrap_or(""));
    update_value(&mut hasher, &failure.value);
    update_part(&mut hasher, evidence.unwrap_or(""));
    for resolution in allowed_resolutions {
        update_part(&mut hasher, resolution);
    }
    update_part(&mut hasher, external_wait_id.unwrap_or(""));
    format!("{:x}", hasher.finalize())
}

fn resolution_digest(
    action_id: &str,
    resolution: &str,
    evidence: Option<&str>,
    action_outcome: Option<CompensationActionOutcome>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"compensation-resolution-v1\0");
    update_part(&mut hasher, action_id);
    update_part(&mut hasher, resolution);
    update_part(&mut hasher, evidence.unwrap_or(""));
    update_part(
        &mut hasher,
        action_outcome.map_or("", CompensationActionOutcome::as_str),
    );
    format!("{:x}", hasher.finalize())
}

/// The reserved child id is derived only from stable run and action identity.
/// It contains a non-numeric path segment, so journal replay never treats it
/// as a numbered child.
pub fn reserved_compensation_child_id(run_id: &str, action_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"compensation-child-v1\0");
    update_part(&mut hasher, run_id);
    update_part(&mut hasher, action_id);
    format!("{run_id}/compensation/{:x}", hasher.finalize())
}

fn action_index(record: &CompensationRecord, action_id: &str) -> Option<usize> {
    record
        .actions
        .iter()
        .position(|action| action.action_id == action_id)
}

fn check_record_version(
    kind: &str,
    corr_id: &str,
    record: &CompensationRecord,
) -> Result<(), Vec<u8>> {
    if record.version != COMPENSATION_RECORD_VERSION {
        return Err(error(
            kind,
            corr_id,
            400,
            COMPENSATION_UNSUPPORTED_VERSION_CODE,
            "unsupported compensation record version",
        ));
    }
    Ok(())
}

fn require_lease(
    state: &OriginState,
    kind: &str,
    corr_id: &str,
    id: &str,
    pid: &str,
    version: i32,
) -> Result<(), Vec<u8>> {
    let Some(task) = state.tasks.get(id) else {
        return Err(error(
            kind,
            corr_id,
            409,
            crate::protocol::CANCEL_NOT_ACQUIRED_CODE,
            "run has no acquired lease",
        ));
    };
    if task.state != "acquired" {
        return Err(error(
            kind,
            corr_id,
            409,
            crate::protocol::CANCEL_NOT_ACQUIRED_CODE,
            "run has no acquired lease",
        ));
    }
    if task.pid.as_deref() != Some(pid) || task.version != version {
        return Err(error(
            kind,
            corr_id,
            409,
            crate::protocol::CANCEL_LEASE_HOLDER_MISMATCH_CODE,
            "only the current lease holder may write compensation",
        ));
    }
    Ok(())
}

fn default_allowed_resolutions() -> Vec<String> {
    DEFAULT_ALLOWED_RESOLUTIONS
        .iter()
        .map(|resolution| (*resolution).to_owned())
        .collect()
}

fn open_intervention(
    record: &mut CompensationRecord,
    action_id: &str,
    failure: CompensationFailure,
    evidence: Option<String>,
    allowed_resolutions: Vec<String>,
    external_wait_id: Option<String>,
    now: i64,
) {
    if record.intervention.is_some() {
        return;
    }
    let allowed_resolutions = if allowed_resolutions.is_empty() {
        default_allowed_resolutions()
    } else {
        allowed_resolutions
    };
    let intent_digest = intervention_digest(
        action_id,
        &failure,
        evidence.as_deref(),
        &allowed_resolutions,
        external_wait_id.as_deref(),
    );
    record.intervention = Some(NeedsIntervention {
        action_id: action_id.to_owned(),
        failure,
        evidence,
        allowed_resolutions,
        external_wait_id,
        status: INTERVENTION_OPEN.to_owned(),
        opened_at: now,
        resolution: None,
        resolution_evidence: None,
        resolved_at: None,
        intent_digest,
        resolution_digest: None,
    });
    record.blocking_action_id = Some(action_id.to_owned());
}

fn clear_wait(record: &mut CompensationRecord) {
    record.external_wait_id = None;
    record.wait_reason = None;
    record.blocking_action_id = None;
}

fn recompute(record: &mut CompensationRecord, allowed_resolutions: &[String], now: i64) {
    if record.phase == PHASE_INTERRUPTED {
        return;
    }

    let failed = record
        .actions
        .iter()
        .find(|action| action.state == ACTION_FAILED)
        .cloned();
    let unknown = record
        .actions
        .iter()
        .find(|action| action.state == ACTION_UNKNOWN)
        .cloned();
    let in_progress = record
        .actions
        .iter()
        .find(|action| action.state == ACTION_IN_PROGRESS);
    let any_report = record
        .actions
        .iter()
        .any(|action| action.state != ACTION_NOT_STARTED);
    let all_completed = !record.actions.is_empty()
        && record
            .actions
            .iter()
            .all(|action| action.state == ACTION_COMPLETED);

    if let Some(action) = failed {
        let failure = action.failure.clone().unwrap_or(CompensationFailure {
            child_id: Some(action.target_child_id.clone()),
            value: Value::default(),
        });
        open_intervention(
            record,
            &action.action_id,
            failure,
            action.evidence.clone(),
            allowed_resolutions.to_vec(),
            None,
            now,
        );
        record.phase = PHASE_COMPENSATION_FAILED.to_owned();
        record.outcome = Some(OUTCOME_COMPENSATION_FAILED.to_owned());
        record.terminal_at.get_or_insert(now);
        record.blocking_action_id = Some(action.action_id.clone());
        record.external_wait_id = None;
        record.wait_reason = None;
    } else if let Some(action) = unknown {
        let failure = action.failure.clone().unwrap_or(CompensationFailure {
            child_id: Some(action.target_child_id.clone()),
            value: Value::default(),
        });
        open_intervention(
            record,
            &action.action_id,
            failure,
            action.evidence.clone(),
            allowed_resolutions.to_vec(),
            None,
            now,
        );
        record.phase = PHASE_NEEDS_INTERVENTION.to_owned();
        record.outcome = None;
        record.terminal_at = None;
        record.blocking_action_id = Some(action.action_id.clone());
    } else if all_completed {
        record.phase = PHASE_COMPLETED.to_owned();
        record.outcome = Some(OUTCOME_COMPLETED.to_owned());
        record.terminal_at.get_or_insert(now);
        clear_wait(record);
    } else if let Some(action) = in_progress {
        record.outcome = None;
        record.terminal_at = None;
        record.phase = if record.external_wait_id.is_some() {
            PHASE_WAITING
        } else {
            PHASE_RUNNING
        }
        .to_owned();
        if record.blocking_action_id.is_none() {
            record.blocking_action_id = Some(action.action_id.clone());
        }
    } else {
        record.outcome = None;
        record.terminal_at = None;
        record.phase = if any_report {
            PHASE_RUNNING
        } else {
            PHASE_DECLARED
        }
        .to_owned();
    }
    record.updated_at = now;
}

fn settle_root_if_terminal(state: &mut OriginState, record: &mut CompensationRecord, now: i64) {
    let terminal = record.outcome.as_deref() == Some(OUTCOME_COMPLETED)
        || record.outcome.as_deref() == Some(OUTCOME_COMPENSATION_FAILED);
    if terminal {
        let pending = state
            .promises
            .get(&record.id)
            .is_some_and(|promise| promise.is_pending());
        if pending {
            crate::promises::settle_promise(
                state,
                &record.id,
                "rejected",
                record.original_failure.value.clone(),
                now,
                now,
            );
        }
    }
    if let Some(promise) = state.promises.get(&record.id) {
        record.root_state = promise.state.clone();
        record.settled_at = promise.settled_at;
    }
}

fn unsupported_version_response(kind: &str, corr_id: &str, record: &CompensationRecord) -> Vec<u8> {
    error_with_record(
        kind,
        corr_id,
        400,
        COMPENSATION_UNSUPPORTED_VERSION_CODE,
        "unsupported compensation record version",
        record,
    )
}

pub fn handle_compensation_begin(
    state: &mut OriginState,
    head: &RequestHead,
    data: &CompensationBeginData,
    now: i64,
) -> Vec<u8> {
    let kind = "compensation.begin";
    if data.record_version != COMPENSATION_RECORD_VERSION {
        return error(
            kind,
            &head.corr_id,
            400,
            COMPENSATION_UNSUPPORTED_VERSION_CODE,
            "unsupported compensation record version",
        );
    }
    let Some(root) = state.promises.get(&data.id) else {
        return error(
            kind,
            &head.corr_id,
            404,
            COMPENSATION_NOT_FOUND_CODE,
            "run not found",
        );
    };
    let root = root.to_promise();

    let original_failure = failure_from_input(&data.original_failure);
    let mut actions = Vec::with_capacity(data.actions.len());
    let mut seen = std::collections::HashSet::new();
    for (index, input) in data.actions.iter().enumerate() {
        if !seen.insert(input.action_id.clone()) {
            return error(
                kind,
                &head.corr_id,
                400,
                COMPENSATION_PLAN_CONFLICT_CODE,
                "action ids must be unique within a run",
            );
        }
        let declaration_index = index as u32;
        let order = input
            .order
            .unwrap_or_else(|| data.actions.len().saturating_sub(index + 1) as u32);
        actions.push(CompensationActionRecord {
            action_id: input.action_id.clone(),
            target_child_id: input.target_child_id.clone(),
            compensation_child_id: reserved_compensation_child_id(&data.id, &input.action_id),
            declaration_index,
            order,
            group: non_empty(input.group.clone().unwrap_or_default()),
            state: ACTION_NOT_STARTED.to_owned(),
            outcome: None,
            failure: None,
            evidence: None,
            started: false,
            reports: Vec::new(),
            reported_at: None,
        });
    }
    let intent_digest =
        begin_intent_digest(&data.id, data.record_version, &original_failure, &actions);

    if let Some(existing) = state.compensations.get(&data.id) {
        if let Err(response) = check_record_version(kind, &head.corr_id, existing) {
            return response;
        }
        if existing.intent_digest != intent_digest {
            return error_with_record(
                kind,
                &head.corr_id,
                409,
                COMPENSATION_PLAN_CONFLICT_CODE,
                "a different compensation plan was already declared",
                existing,
            );
        }
        let promise = state
            .promises
            .get(&data.id)
            .map(|promise| promise.to_promise())
            .unwrap_or(root);
        return record_response(kind, &head.corr_id, existing, &promise, Some(false));
    }

    if !root.state.eq("pending") {
        return error(
            kind,
            &head.corr_id,
            409,
            COMPENSATION_RUN_NOT_PENDING_CODE,
            "compensation requires a pending run",
        );
    }
    if let Err(response) = require_lease(
        state,
        kind,
        &head.corr_id,
        &data.id,
        &data.pid,
        data.version,
    ) {
        return response;
    }

    let record = CompensationRecord {
        version: COMPENSATION_RECORD_VERSION,
        id: data.id.clone(),
        phase: PHASE_DECLARED.to_owned(),
        outcome: None,
        original_failure,
        actions,
        intervention: None,
        blocking_action_id: None,
        external_wait_id: None,
        wait_reason: None,
        intent_digest,
        created_at: now,
        updated_at: now,
        terminal_at: None,
        root_state: root.state.clone(),
        settled_at: None,
    };
    state.compensations.insert(data.id.clone(), record.clone());
    record_response(kind, &head.corr_id, &record, &root, Some(true))
}

pub fn handle_compensation_get(
    state: &OriginState,
    head: &RequestHead,
    data: &CompensationGetData,
    _now: i64,
) -> Vec<u8> {
    let kind = "compensation.get";
    let Some(record) = state.compensations.get(&data.id) else {
        return error(
            kind,
            &head.corr_id,
            404,
            COMPENSATION_NOT_FOUND_CODE,
            "compensation not found",
        );
    };
    if let Err(response) = check_record_version(kind, &head.corr_id, record) {
        return response;
    }
    let Some(root) = state.promises.get(&data.id) else {
        return error(
            kind,
            &head.corr_id,
            404,
            COMPENSATION_NOT_FOUND_CODE,
            "run not found",
        );
    };
    record_response(kind, &head.corr_id, record, &root.to_promise(), None)
}

pub fn handle_compensation_report_action(
    state: &mut OriginState,
    head: &RequestHead,
    data: &CompensationReportActionData,
    now: i64,
) -> Vec<u8> {
    let kind = "compensation.action_report";
    let Some(mut record) = state.compensations.get(&data.id).cloned() else {
        return error(
            kind,
            &head.corr_id,
            404,
            COMPENSATION_NOT_FOUND_CODE,
            "compensation not found",
        );
    };
    if record.version != COMPENSATION_RECORD_VERSION {
        return unsupported_version_response(kind, &head.corr_id, &record);
    }
    let Some(index) = action_index(&record, &data.action_id) else {
        return error_with_record(
            kind,
            &head.corr_id,
            404,
            COMPENSATION_ACTION_NOT_FOUND_CODE,
            "compensation action not found",
            &record,
        );
    };

    if let Some(existing_outcome) = record.actions[index].outcome.clone() {
        let incoming = data.outcome.map(|outcome| outcome.as_str().to_owned());
        if incoming.as_deref() != Some(existing_outcome.as_str()) {
            return error_with_record(
                kind,
                &head.corr_id,
                409,
                COMPENSATION_ACTION_CONFLICT_CODE,
                "action already has a different outcome",
                &record,
            );
        }
        let Some(root) = state.promises.get(&data.id) else {
            return error(
                kind,
                &head.corr_id,
                404,
                COMPENSATION_NOT_FOUND_CODE,
                "run not found",
            );
        };
        return record_response(kind, &head.corr_id, &record, &root.to_promise(), None);
    }

    if record.outcome.is_some() || record.phase == PHASE_INTERRUPTED {
        return error_with_record(
            kind,
            &head.corr_id,
            409,
            COMPENSATION_CLOSED_CODE,
            "compensation is terminal",
            &record,
        );
    }
    if let Err(response) = require_lease(
        state,
        kind,
        &head.corr_id,
        &data.id,
        &data.pid,
        data.version,
    ) {
        return response;
    }

    let action = &mut record.actions[index];
    action.started = true;
    let Some(outcome) = data.outcome else {
        action.state = ACTION_IN_PROGRESS.to_owned();
        action.outcome = None;
        action.reported_at = Some(now);
        record.blocking_action_id = Some(action.action_id.clone());
        if !data.external_wait_id.is_empty() {
            record.external_wait_id = Some(data.external_wait_id.clone());
        }
        if !data.wait_reason.is_empty() {
            record.wait_reason = Some(data.wait_reason.clone());
        }
        record.phase = if record.external_wait_id.is_some() {
            PHASE_WAITING.to_owned()
        } else {
            PHASE_RUNNING.to_owned()
        };
        record.updated_at = now;
        let Some(root) = state.promises.get(&data.id) else {
            return error(
                kind,
                &head.corr_id,
                404,
                COMPENSATION_NOT_FOUND_CODE,
                "run not found",
            );
        };
        let promise = root.to_promise();
        state.compensations.insert(data.id.clone(), record.clone());
        return record_response(kind, &head.corr_id, &record, &promise, None);
    };

    let failure = failure_from_input(&data.failure);
    let failure = failure_is_present(&failure).then_some(failure);
    let evidence = non_empty(data.evidence.clone());
    action.state = outcome.as_str().to_owned();
    action.outcome = Some(outcome.as_str().to_owned());
    action.failure = failure.clone();
    action.evidence = evidence.clone();
    action.reported_at = Some(now);
    action.reports.push(CompensationActionReport {
        outcome: outcome.as_str().to_owned(),
        failure,
        evidence,
        pid: data.pid.clone(),
        version: data.version,
        reported_at: now,
    });
    if record.blocking_action_id.as_deref() == Some(action.action_id.as_str()) {
        record.external_wait_id = None;
        record.wait_reason = None;
    }
    record.blocking_action_id = Some(action.action_id.clone());

    recompute(&mut record, &data.allowed_resolutions, now);
    settle_root_if_terminal(state, &mut record, now);
    let Some(root) = state.promises.get(&data.id) else {
        return error(
            kind,
            &head.corr_id,
            404,
            COMPENSATION_NOT_FOUND_CODE,
            "run not found",
        );
    };
    let promise = root.to_promise();
    state.compensations.insert(data.id.clone(), record.clone());
    record_response(kind, &head.corr_id, &record, &promise, None)
}

pub fn handle_compensation_open_intervention(
    state: &mut OriginState,
    head: &RequestHead,
    data: &CompensationOpenInterventionData,
    now: i64,
) -> Vec<u8> {
    let kind = "compensation.intervention_open";
    let Some(mut record) = state.compensations.get(&data.id).cloned() else {
        return error(
            kind,
            &head.corr_id,
            404,
            COMPENSATION_NOT_FOUND_CODE,
            "compensation not found",
        );
    };
    if record.version != COMPENSATION_RECORD_VERSION {
        return unsupported_version_response(kind, &head.corr_id, &record);
    }
    if action_index(&record, &data.action_id).is_none() {
        return error_with_record(
            kind,
            &head.corr_id,
            404,
            COMPENSATION_ACTION_NOT_FOUND_CODE,
            "compensation action not found",
            &record,
        );
    }

    let failure = failure_from_input(&data.failure);
    let evidence = non_empty(data.evidence.clone());
    let external_wait_id = non_empty(data.external_wait_id.clone());
    let digest = intervention_digest(
        &data.action_id,
        &failure,
        evidence.as_deref(),
        &data.allowed_resolutions,
        external_wait_id.as_deref(),
    );
    if let Some(existing) = record.intervention.as_ref() {
        if existing.intent_digest == digest {
            let Some(root) = state.promises.get(&data.id) else {
                return error(
                    kind,
                    &head.corr_id,
                    404,
                    COMPENSATION_NOT_FOUND_CODE,
                    "run not found",
                );
            };
            return record_response(kind, &head.corr_id, &record, &root.to_promise(), None);
        }
        return error_with_record(
            kind,
            &head.corr_id,
            409,
            COMPENSATION_INTERVENTION_CONFLICT_CODE,
            "compensation already has a different intervention",
            &record,
        );
    }
    if record.outcome.is_some() || record.phase == PHASE_INTERRUPTED {
        return error_with_record(
            kind,
            &head.corr_id,
            409,
            COMPENSATION_CLOSED_CODE,
            "compensation is terminal",
            &record,
        );
    }
    if let Err(response) = require_lease(
        state,
        kind,
        &head.corr_id,
        &data.id,
        &data.pid,
        data.version,
    ) {
        return response;
    }

    let index = action_index(&record, &data.action_id).unwrap();
    let action = &mut record.actions[index];
    if action.state == ACTION_NOT_STARTED {
        action.state = ACTION_IN_PROGRESS.to_owned();
        action.started = true;
    }
    record.phase = PHASE_NEEDS_INTERVENTION.to_owned();
    record.blocking_action_id = Some(data.action_id.clone());
    if external_wait_id.is_some() {
        record.external_wait_id = external_wait_id.clone();
    }
    open_intervention(
        &mut record,
        &data.action_id,
        failure,
        evidence,
        data.allowed_resolutions.clone(),
        external_wait_id,
        now,
    );
    record.updated_at = now;

    let Some(root) = state.promises.get(&data.id) else {
        return error(
            kind,
            &head.corr_id,
            404,
            COMPENSATION_NOT_FOUND_CODE,
            "run not found",
        );
    };
    let promise = root.to_promise();
    state.compensations.insert(data.id.clone(), record.clone());
    record_response(kind, &head.corr_id, &record, &promise, None)
}

pub fn handle_compensation_resolve(
    state: &mut OriginState,
    head: &RequestHead,
    data: &CompensationResolveData,
    now: i64,
) -> Vec<u8> {
    let kind = "compensation.resolve";
    let Some(mut record) = state.compensations.get(&data.id).cloned() else {
        return error(
            kind,
            &head.corr_id,
            404,
            COMPENSATION_NOT_FOUND_CODE,
            "compensation not found",
        );
    };
    if record.version != COMPENSATION_RECORD_VERSION {
        return unsupported_version_response(kind, &head.corr_id, &record);
    }
    let Some(intervention) = record.intervention.clone() else {
        return error_with_record(
            kind,
            &head.corr_id,
            409,
            COMPENSATION_INTERVENTION_CONFLICT_CODE,
            "compensation has no intervention",
            &record,
        );
    };
    if intervention.action_id != data.action_id {
        return error_with_record(
            kind,
            &head.corr_id,
            409,
            COMPENSATION_INTERVENTION_CONFLICT_CODE,
            "intervention belongs to a different action",
            &record,
        );
    }

    let digest = resolution_digest(
        &data.action_id,
        &data.resolution,
        non_empty(data.evidence.clone()).as_deref(),
        data.action_outcome,
    );
    if intervention.status == INTERVENTION_RESOLVED {
        if intervention.resolution_digest.as_deref() == Some(digest.as_str()) {
            let Some(root) = state.promises.get(&data.id) else {
                return error(
                    kind,
                    &head.corr_id,
                    404,
                    COMPENSATION_NOT_FOUND_CODE,
                    "run not found",
                );
            };
            return record_response(kind, &head.corr_id, &record, &root.to_promise(), None);
        }
        return error_with_record(
            kind,
            &head.corr_id,
            409,
            COMPENSATION_RESOLUTION_CONFLICT_CODE,
            "intervention was already resolved differently",
            &record,
        );
    }
    if !intervention
        .allowed_resolutions
        .iter()
        .any(|allowed| allowed == &data.resolution)
    {
        return error_with_record(
            kind,
            &head.corr_id,
            400,
            COMPENSATION_INVALID_RESOLUTION_CODE,
            "resolution is not allowed for this intervention",
            &record,
        );
    }
    let Some(index) = action_index(&record, &data.action_id) else {
        return error_with_record(
            kind,
            &head.corr_id,
            404,
            COMPENSATION_ACTION_NOT_FOUND_CODE,
            "compensation action not found",
            &record,
        );
    };
    if let Some(outcome) = data.action_outcome {
        let action = &record.actions[index];
        if action.state != ACTION_UNKNOWN && action.outcome.as_deref() != Some(outcome.as_str()) {
            return error_with_record(
                kind,
                &head.corr_id,
                409,
                COMPENSATION_RESOLUTION_CONFLICT_CODE,
                "a settled action outcome cannot be changed by resolution",
                &record,
            );
        }
    }

    if let Some(intervention) = record.intervention.as_mut() {
        intervention.status = INTERVENTION_RESOLVED.to_owned();
        intervention.resolution = Some(data.resolution.clone());
        intervention.resolution_evidence = non_empty(data.evidence.clone());
        intervention.resolved_at = Some(now);
        intervention.resolution_digest = Some(digest);
    }
    if let Some(outcome) = data
        .action_outcome
        .filter(|_| record.actions[index].state == ACTION_UNKNOWN)
    {
        let action = &mut record.actions[index];
        action.started = true;
        action.state = outcome.as_str().to_owned();
        action.outcome = Some(outcome.as_str().to_owned());
        action.reported_at = Some(now);
        action.reports.push(CompensationActionReport {
            outcome: outcome.as_str().to_owned(),
            failure: action.failure.clone(),
            evidence: non_empty(data.evidence.clone()),
            pid: String::new(),
            version: 0,
            reported_at: now,
        });
    }

    recompute(&mut record, &[], now);
    settle_root_if_terminal(state, &mut record, now);
    let Some(root) = state.promises.get(&data.id) else {
        return error(
            kind,
            &head.corr_id,
            404,
            COMPENSATION_NOT_FOUND_CODE,
            "run not found",
        );
    };
    let promise = root.to_promise();
    state.compensations.insert(data.id.clone(), record.clone());
    record_response(kind, &head.corr_id, &record, &promise, None)
}

/// Marks an open compensation record interrupted after cancellation wins.
/// Completed and permanently failed action outcomes remain in the record.
pub fn interrupt_for_cancellation(state: &mut OriginState, id: &str, now: i64) {
    let Some(mut record) = state.compensations.get(id).cloned() else {
        return;
    };
    if record.version != COMPENSATION_RECORD_VERSION || record.outcome.is_some() {
        return;
    }
    for action in &mut record.actions {
        match action.state.as_str() {
            ACTION_COMPLETED | ACTION_FAILED => {}
            ACTION_IN_PROGRESS => {
                action.state = ACTION_UNKNOWN.to_owned();
                action.outcome = Some(ACTION_UNKNOWN.to_owned());
                action.started = true;
            }
            _ => {
                action.state = ACTION_NOT_STARTED.to_owned();
                action.outcome = None;
            }
        }
    }
    if let Some(action) = record
        .actions
        .iter()
        .find(|action| action.state == ACTION_UNKNOWN || action.state == ACTION_NOT_STARTED)
    {
        record.blocking_action_id = Some(action.action_id.clone());
    }
    record.phase = PHASE_INTERRUPTED.to_owned();
    record.outcome = Some(OUTCOME_INTERRUPTED.to_owned());
    record.terminal_at = Some(now);
    record.updated_at = now;
    if let Some(root) = state.promises.get(id) {
        record.root_state = root.state.clone();
        record.settled_at = root.settled_at;
    }
    state.compensations.insert(id.to_owned(), record);
}

pub fn open_record(state: &OriginState, id: &str) -> Option<CompensationRecord> {
    state
        .compensations
        .get(id)
        .filter(|record| record.outcome.is_none() && record.phase != PHASE_INTERRUPTED)
        .cloned()
}

pub fn root_settlement_refusal(kind: &str, corr_id: &str, record: &CompensationRecord) -> Vec<u8> {
    error_with_record(
        kind,
        corr_id,
        409,
        COMPENSATION_OPEN_CODE,
        "root settlement is refused while compensation is open",
        record,
    )
}
