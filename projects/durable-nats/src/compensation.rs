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
    COMPENSATION_INTERVENTION_CONFLICT_CODE, COMPENSATION_INVALID_PLAN_CODE,
    COMPENSATION_INVALID_RESOLUTION_CODE, COMPENSATION_NOT_FOUND_CODE, COMPENSATION_OPEN_CODE,
    COMPENSATION_PLAN_CONFLICT_CODE, COMPENSATION_RECORD_VERSION,
    COMPENSATION_RESOLUTION_CONFLICT_CODE, COMPENSATION_RUN_NOT_PENDING_CODE,
    COMPENSATION_UNSUPPORTED_VERSION_CODE,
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
    ensure_intervention_history(record);
    if record
        .intervention
        .as_ref()
        .is_some_and(|intervention| intervention.status == INTERVENTION_OPEN)
    {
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
    let intervention = NeedsIntervention {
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
    };
    record.intervention = Some(intervention.clone());
    record.interventions.push(intervention);
}

fn same_intervention(left: &NeedsIntervention, right: &NeedsIntervention) -> bool {
    left.action_id == right.action_id
        && left.intent_digest == right.intent_digest
        && left.opened_at == right.opened_at
}

fn ensure_intervention_history(record: &mut CompensationRecord) {
    let Some(current) = record.intervention.clone() else {
        return;
    };
    if !record
        .interventions
        .iter()
        .any(|intervention| same_intervention(intervention, &current))
    {
        record.interventions.push(current);
    }
}

fn sync_intervention_history(record: &mut CompensationRecord) {
    let Some(current) = record.intervention.clone() else {
        return;
    };
    if let Some(retained) = record
        .interventions
        .iter_mut()
        .rev()
        .find(|intervention| same_intervention(intervention, &current))
    {
        *retained = current;
    } else {
        record.interventions.push(current);
    }
}

fn resolution_has_no_action_outcome(intervention: &NeedsIntervention) -> bool {
    let (Some(resolution), Some(retained_digest)) = (
        intervention.resolution.as_deref(),
        intervention.resolution_digest.as_deref(),
    ) else {
        return false;
    };
    resolution_digest(
        &intervention.action_id,
        resolution,
        intervention.resolution_evidence.as_deref(),
        None,
    ) == retained_digest
}

fn worker_may_settle_unknown(
    record: &CompensationRecord,
    action: &CompensationActionRecord,
) -> bool {
    if action.state != ACTION_UNKNOWN || action.outcome.as_deref() != Some(ACTION_UNKNOWN) {
        return false;
    }
    record
        .interventions
        .iter()
        .rev()
        .find(|intervention| intervention.action_id == action.action_id)
        .is_some_and(|intervention| {
            intervention.status == INTERVENTION_RESOLVED
                && resolution_has_no_action_outcome(intervention)
        })
}

fn clear_wait(record: &mut CompensationRecord) {
    record.external_wait_id = None;
    record.wait_reason = None;
    record.blocking_action_id = None;
}

fn set_wait_from_action(record: &mut CompensationRecord, action: &CompensationActionRecord) {
    record.external_wait_id = action.external_wait_id.clone();
    record.wait_reason = action.wait_reason.clone();
}

fn failure_for_action(action: &CompensationActionRecord) -> CompensationFailure {
    action.failure.clone().unwrap_or(CompensationFailure {
        child_id: Some(action.target_child_id.clone()),
        value: Value::default(),
    })
}

fn recompute(
    record: &mut CompensationRecord,
    now: i64,
    allow_new_intervention: bool,
    exclude_action: Option<&str>,
) {
    if record.phase == PHASE_INTERRUPTED {
        return;
    }
    ensure_intervention_history(record);

    let failed = record
        .actions
        .iter()
        .find(|action| action.state == ACTION_FAILED)
        .cloned();
    let any_report = record
        .actions
        .iter()
        .any(|action| action.state != ACTION_NOT_STARTED);
    let all_completed = !record.actions.is_empty()
        && record
            .actions
            .iter()
            .all(|action| action.state == ACTION_COMPLETED);
    let current_intervention = record
        .intervention
        .as_ref()
        .filter(|intervention| intervention.status == INTERVENTION_OPEN)
        .cloned();

    if let Some(action) = failed {
        if current_intervention.is_none() && allow_new_intervention {
            open_intervention(
                record,
                &action.action_id,
                failure_for_action(&action),
                action.evidence.clone(),
                action.allowed_resolutions.clone(),
                None,
                now,
            );
        }
        record.phase = PHASE_COMPENSATION_FAILED.to_owned();
        record.outcome = Some(OUTCOME_COMPENSATION_FAILED.to_owned());
        record.terminal_at.get_or_insert(now);
        record.blocking_action_id = Some(
            record
                .intervention
                .as_ref()
                .filter(|intervention| intervention.status == INTERVENTION_OPEN)
                .map(|intervention| intervention.action_id.clone())
                .unwrap_or_else(|| action.action_id.clone()),
        );
        record.external_wait_id = None;
        record.wait_reason = None;
        record.updated_at = now;
        return;
    }

    if all_completed && current_intervention.is_none() {
        record.phase = PHASE_COMPLETED.to_owned();
        record.outcome = Some(OUTCOME_COMPLETED.to_owned());
        record.terminal_at.get_or_insert(now);
        clear_wait(record);
        record.updated_at = now;
        return;
    }

    let mut open_after = current_intervention;
    if open_after.is_none() && allow_new_intervention {
        let next = record
            .actions
            .iter()
            .find(|action| {
                action.state == ACTION_UNKNOWN
                    && exclude_action != Some(action.action_id.as_str())
                    && !worker_may_settle_unknown(record, action)
            })
            .cloned();
        if let Some(action) = next {
            open_intervention(
                record,
                &action.action_id,
                failure_for_action(&action),
                action.evidence.clone(),
                action.allowed_resolutions.clone(),
                action.external_wait_id.clone(),
                now,
            );
            open_after = record.intervention.clone();
        }
    }

    if let Some(intervention) = open_after {
        record.phase = PHASE_NEEDS_INTERVENTION.to_owned();
        record.outcome = None;
        record.terminal_at = None;
        record.blocking_action_id = Some(intervention.action_id.clone());
        let action = record
            .actions
            .iter()
            .find(|action| action.action_id == intervention.action_id)
            .cloned();
        if let Some(action) = action {
            set_wait_from_action(record, &action);
            if record.external_wait_id.is_none() {
                record.external_wait_id = intervention.external_wait_id.clone();
            }
        } else {
            record.external_wait_id = intervention.external_wait_id.clone();
            record.wait_reason = None;
        }
        record.updated_at = now;
        return;
    }

    if all_completed {
        record.phase = PHASE_COMPLETED.to_owned();
        record.outcome = Some(OUTCOME_COMPLETED.to_owned());
        record.terminal_at.get_or_insert(now);
        clear_wait(record);
        record.updated_at = now;
        return;
    }

    let running_action = record
        .actions
        .iter()
        .find(|action| action.state == ACTION_IN_PROGRESS && action.external_wait_id.is_none())
        .cloned();
    let waiting_action = record
        .actions
        .iter()
        .find(|action| action.state == ACTION_IN_PROGRESS && action.external_wait_id.is_some())
        .cloned();
    let unknown_action = record
        .actions
        .iter()
        .find(|action| action.state == ACTION_UNKNOWN)
        .cloned();

    record.outcome = None;
    record.terminal_at = None;
    if let Some(action) = running_action {
        record.phase = PHASE_RUNNING.to_owned();
        clear_wait(record);
        record.blocking_action_id = Some(action.action_id);
    } else if let Some(action) = waiting_action {
        record.phase = PHASE_WAITING.to_owned();
        set_wait_from_action(record, &action);
        record.blocking_action_id = Some(action.action_id);
    } else if let Some(action) = unknown_action {
        record.phase = PHASE_RUNNING.to_owned();
        clear_wait(record);
        record.blocking_action_id = Some(action.action_id);
    } else {
        record.phase = if any_report {
            PHASE_RUNNING
        } else {
            PHASE_DECLARED
        }
        .to_owned();
        clear_wait(record);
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
                COMPENSATION_INVALID_PLAN_CODE,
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
            external_wait_id: None,
            wait_reason: None,
            allowed_resolutions: Vec::new(),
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

    // An empty plan can never complete. Matching retries of records written
    // by an older engine still replay above, but no new empty record is written.
    if actions.is_empty() {
        return error(
            kind,
            &head.corr_id,
            400,
            COMPENSATION_INVALID_PLAN_CODE,
            "a compensation plan requires at least one action",
        );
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
        interventions: Vec::new(),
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
    let Some(mut record) = state.compensations.get(&data.id).cloned() else {
        return error(
            kind,
            &head.corr_id,
            404,
            COMPENSATION_NOT_FOUND_CODE,
            "compensation not found",
        );
    };
    if let Err(response) = check_record_version(kind, &head.corr_id, &record) {
        return response;
    }
    ensure_intervention_history(&mut record);
    let Some(root) = state.promises.get(&data.id) else {
        return error(
            kind,
            &head.corr_id,
            404,
            COMPENSATION_NOT_FOUND_CODE,
            "run not found",
        );
    };
    record_response(kind, &head.corr_id, &record, &root.to_promise(), None)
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
    ensure_intervention_history(&mut record);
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

    let mut reopen_unknown = false;
    if let Some(existing_outcome) = record.actions[index].outcome.clone() {
        let incoming = data.outcome;
        let same =
            incoming.map(CompensationActionOutcome::as_str) == Some(existing_outcome.as_str());
        if same {
            let authorized_unknown = existing_outcome == ACTION_UNKNOWN
                && record.outcome.is_none()
                && record.phase != PHASE_INTERRUPTED
                && worker_may_settle_unknown(&record, &record.actions[index]);
            if !(authorized_unknown && incoming == Some(CompensationActionOutcome::Unknown)) {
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
            reopen_unknown = true;
        } else {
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
            let authorized_settlement = existing_outcome == ACTION_UNKNOWN
                && incoming.is_some_and(|outcome| outcome != CompensationActionOutcome::Unknown)
                && worker_may_settle_unknown(&record, &record.actions[index]);
            if !authorized_settlement {
                return error_with_record(
                    kind,
                    &head.corr_id,
                    409,
                    COMPENSATION_ACTION_CONFLICT_CODE,
                    "action already has a different outcome",
                    &record,
                );
            }
        }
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

    {
        let action = &mut record.actions[index];
        action.started = true;
        if let Some(outcome) = data.outcome {
            let failure = failure_from_input(&data.failure);
            let failure = failure_is_present(&failure).then_some(failure);
            let evidence = non_empty(data.evidence.clone());
            action.state = outcome.as_str().to_owned();
            action.outcome = Some(outcome.as_str().to_owned());
            action.failure = failure.clone();
            action.evidence = evidence.clone();
            action.reported_at = Some(now);
            if !data.allowed_resolutions.is_empty() {
                action.allowed_resolutions = data.allowed_resolutions.clone();
            }
            if outcome == CompensationActionOutcome::Unknown {
                action.external_wait_id = non_empty(data.external_wait_id.clone());
                action.wait_reason = if action.external_wait_id.is_some() {
                    non_empty(data.wait_reason.clone())
                } else {
                    None
                };
            } else {
                action.external_wait_id = None;
                action.wait_reason = None;
            }
            action.reports.push(CompensationActionReport {
                outcome: outcome.as_str().to_owned(),
                failure,
                evidence,
                pid: data.pid.clone(),
                version: data.version,
                reported_at: now,
            });
        } else {
            action.state = ACTION_IN_PROGRESS.to_owned();
            action.outcome = None;
            action.reported_at = Some(now);
            action.external_wait_id = non_empty(data.external_wait_id.clone());
            action.wait_reason = if action.external_wait_id.is_some() {
                non_empty(data.wait_reason.clone())
            } else {
                None
            };
        }
    }

    let allow_new_intervention = !reopen_unknown;
    if reopen_unknown {
        let action = record.actions[index].clone();
        open_intervention(
            &mut record,
            &action.action_id,
            failure_for_action(&action),
            action.evidence.clone(),
            action.allowed_resolutions.clone(),
            action.external_wait_id.clone(),
            now,
        );
    }

    recompute(&mut record, now, allow_new_intervention, None);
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
    let allowed_resolutions = if data.allowed_resolutions.is_empty() {
        default_allowed_resolutions()
    } else {
        data.allowed_resolutions.clone()
    };
    let digest = intervention_digest(
        &data.action_id,
        &failure,
        evidence.as_deref(),
        &allowed_resolutions,
        external_wait_id.as_deref(),
    );
    if let Some(existing) = record
        .intervention
        .as_ref()
        .filter(|intervention| intervention.status == INTERVENTION_OPEN)
    {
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
    {
        let action = &mut record.actions[index];
        if action.state == ACTION_NOT_STARTED {
            action.state = ACTION_IN_PROGRESS.to_owned();
            action.started = true;
        }
        action.allowed_resolutions = allowed_resolutions.clone();
        if external_wait_id.is_some() {
            action.external_wait_id = external_wait_id.clone();
        }
    }
    open_intervention(
        &mut record,
        &data.action_id,
        failure,
        evidence,
        allowed_resolutions,
        external_wait_id,
        now,
    );
    recompute(&mut record, now, false, None);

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
    let digest = resolution_digest(
        &data.action_id,
        &data.resolution,
        non_empty(data.evidence.clone()).as_deref(),
        data.action_outcome,
    );
    if data.action_outcome == Some(CompensationActionOutcome::Unknown) {
        return error_with_record(
            kind,
            &head.corr_id,
            400,
            COMPENSATION_INVALID_RESOLUTION_CODE,
            "an unknown actionOutcome cannot settle an intervention",
            &record,
        );
    }
    ensure_intervention_history(&mut record);
    if record.interventions.iter().any(|retained| {
        retained.status == INTERVENTION_RESOLVED
            && retained.resolution_digest.as_deref() == Some(digest.as_str())
    }) {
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
    let terminal_failed = record.outcome.as_deref() == Some(OUTCOME_COMPENSATION_FAILED)
        && record.phase != PHASE_INTERRUPTED;
    if (record.outcome.is_some() && !terminal_failed) || record.phase == PHASE_INTERRUPTED {
        return error_with_record(
            kind,
            &head.corr_id,
            409,
            COMPENSATION_CLOSED_CODE,
            "compensation is terminal",
            &record,
        );
    }
    if terminal_failed && data.resolution == "retry" {
        return error_with_record(
            kind,
            &head.corr_id,
            409,
            COMPENSATION_CLOSED_CODE,
            "compensation is terminal",
            &record,
        );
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
        let retained = record.interventions.iter().rev().find(|retained| {
            retained.action_id == data.action_id && retained.status == INTERVENTION_RESOLVED
        });
        return error_with_record(
            kind,
            &head.corr_id,
            409,
            if retained.is_some() {
                COMPENSATION_RESOLUTION_CONFLICT_CODE
            } else {
                COMPENSATION_INTERVENTION_CONFLICT_CODE
            },
            if retained.is_some() {
                "intervention was already resolved differently"
            } else {
                "intervention belongs to a different action"
            },
            &record,
        );
    }
    if intervention.status == INTERVENTION_RESOLVED {
        return error_with_record(
            kind,
            &head.corr_id,
            409,
            COMPENSATION_RESOLUTION_CONFLICT_CODE,
            "intervention was already resolved differently",
            &record,
        );
    }
    let terminal_mark_acknowledgment =
        terminal_failed && matches!(data.resolution.as_str(), "mark_completed" | "mark_failed");
    if !terminal_mark_acknowledgment
        && !intervention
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
    if terminal_failed {
        let action = &record.actions[index];
        let settled = matches!(action.state.as_str(), ACTION_COMPLETED | ACTION_FAILED);
        let effective_outcome = if settled {
            Some(action.state.as_str())
        } else {
            data.action_outcome
                .filter(|outcome| *outcome != CompensationActionOutcome::Unknown)
                .map(CompensationActionOutcome::as_str)
        };
        let Some(effective_outcome) = effective_outcome else {
            return error_with_record(
                kind,
                &head.corr_id,
                409,
                COMPENSATION_CLOSED_CODE,
                "compensation is terminal",
                &record,
            );
        };
        let label_outcome = match data.resolution.as_str() {
            "mark_completed" => Some(ACTION_COMPLETED),
            "mark_failed" => Some(ACTION_FAILED),
            _ => None,
        };
        let requested = data.action_outcome.map(CompensationActionOutcome::as_str);
        if label_outcome.is_some_and(|label| label != effective_outcome)
            || requested.is_some_and(|requested| requested != effective_outcome)
        {
            return error_with_record(
                kind,
                &head.corr_id,
                409,
                COMPENSATION_RESOLUTION_CONFLICT_CODE,
                "a settled action outcome cannot be changed by resolution",
                &record,
            );
        }
    } else if let Some(outcome) = data.action_outcome {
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
    sync_intervention_history(&mut record);
    if let Some(outcome) = data.action_outcome.filter(|_| {
        !matches!(
            record.actions[index].state.as_str(),
            ACTION_COMPLETED | ACTION_FAILED
        )
    }) {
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

    recompute(&mut record, now, !terminal_failed, Some(&data.action_id));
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

fn interrupt_open_record(state: &mut OriginState, id: &str, terminal_at: i64, updated_at: i64) {
    let Some(mut record) = state.compensations.get(id).cloned() else {
        return;
    };
    if record.version != COMPENSATION_RECORD_VERSION || record.outcome.is_some() {
        return;
    }
    for action in &mut record.actions {
        match action.state.as_str() {
            ACTION_COMPLETED | ACTION_FAILED => {}
            ACTION_UNKNOWN => {}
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
    record.terminal_at = Some(terminal_at);
    record.updated_at = updated_at;
    if let Some(root) = state.promises.get(id) {
        record.root_state = root.state.clone();
        record.settled_at = root.settled_at;
    }
    state.compensations.insert(id.to_owned(), record);
}

/// Marks an open compensation record interrupted after cancellation wins.
/// Completed and permanently failed action outcomes remain in the record.
pub fn interrupt_for_cancellation(state: &mut OriginState, id: &str, now: i64) {
    interrupt_open_record(state, id, now, now);
}

/// The absolute root deadline wins the same terminal race as cancellation.
pub fn interrupt_for_timeout(state: &mut OriginState, id: &str, timeout_at: i64, now: i64) {
    interrupt_open_record(state, id, timeout_at, now);
}

pub fn open_record(state: &OriginState, id: &str) -> Option<CompensationRecord> {
    state
        .compensations
        .get(id)
        .filter(|record| record.outcome.is_none() && record.phase != PHASE_INTERRUPTED)
        .cloned()
}

pub fn root_settlement_refusal(kind: &str, corr_id: &str, record: &CompensationRecord) -> Vec<u8> {
    crate::protocol::response(kind, corr_id, 409, root_settlement_refusal_data(record))
}

pub fn root_settlement_refusal_data(record: &CompensationRecord) -> serde_json::Value {
    serde_json::json!({
        "code": COMPENSATION_OPEN_CODE,
        "message": "root settlement is refused while compensation is open",
        "compensation": record,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{RawRequest, RequestHead, VERSION};
    use serde_json::json;

    fn call(state: &mut OriginState, kind: &str, data: serde_json::Value) -> serde_json::Value {
        let req = RawRequest {
            kind: kind.to_owned(),
            head: RequestHead {
                corr_id: "test".to_owned(),
                version: VERSION.to_owned(),
                origin: "origin".to_owned(),
                debug_time: None,
            },
            data: serde_json::value::RawValue::from_string(data.to_string()).unwrap(),
        };
        serde_json::from_slice(
            &crate::handler::dispatch(state, &req, None, None, 1_700_000_000_000, false).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn empty_begin_replays_a_record_written_by_an_older_engine() {
        let mut state = OriginState::new("origin");
        let created = call(
            &mut state,
            "promise.create",
            json!({
                "id": "run-1",
                "timeoutAt": 1_700_003_600_000i64,
                "param": {},
                "tags": {"workflow:target": "nats://workers"}
            }),
        );
        assert_eq!(created["head"]["status"], 200, "{created}");

        let original_failure = failure_from_input(&CompensationFailureInput {
            child_id: String::new(),
            value: Value {
                headers: None,
                data: Some("YmlsbGluZw==".to_owned()),
            },
        });
        let record = CompensationRecord {
            version: COMPENSATION_RECORD_VERSION,
            id: "run-1".to_owned(),
            phase: PHASE_DECLARED.to_owned(),
            outcome: None,
            original_failure: original_failure.clone(),
            actions: Vec::new(),
            intervention: None,
            interventions: Vec::new(),
            blocking_action_id: None,
            external_wait_id: None,
            wait_reason: None,
            intent_digest: begin_intent_digest(
                "run-1",
                COMPENSATION_RECORD_VERSION,
                &original_failure,
                &[],
            ),
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_000_000,
            terminal_at: None,
            root_state: "pending".to_owned(),
            settled_at: None,
        };
        state.compensations.insert("run-1".to_owned(), record);

        let response = call(
            &mut state,
            "compensation.begin",
            json!({
                "id": "run-1",
                "pid": "worker-a",
                "version": 0,
                "recordVersion": 1,
                "originalFailure": {"value": {"data": "YmlsbGluZw=="}},
                "actions": [],
            }),
        );
        assert_eq!(response["head"]["status"], 200, "{response}");
        assert_eq!(response["data"]["created"], false, "{response}");
        assert!(response["data"]["compensation"]["actions"]
            .as_array()
            .unwrap()
            .is_empty());
    }
}
