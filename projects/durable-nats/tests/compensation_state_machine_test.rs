//! State-machine acceptance tests for durable run compensation.
//!
//! The engine records plans and outcomes. These tests drive the public
//! dispatch entry point with the same envelopes a caller sends.

use durable_nats::engine::{EngineInfo, RUN_COMPENSATION_CAPABILITY};
use durable_nats::handler::dispatch;
use durable_nats::protocol::{RawRequest, RequestHead, VERSION};
use durable_nats::store::OriginState;
use serde_json::{json, Value as Json};

const NOW: i64 = 1_700_000_000_000;
const ORIGIN: &str = "compensation-origin";
const TIMEOUT: i64 = NOW + 3_600_000;

fn call(state: &mut OriginState, kind: &str, data: Json, now: i64) -> Json {
    let req = RawRequest {
        kind: kind.to_owned(),
        head: RequestHead {
            corr_id: "test".to_owned(),
            version: VERSION.to_owned(),
            origin: ORIGIN.to_owned(),
            debug_time: None,
        },
        data: serde_json::value::RawValue::from_string(data.to_string()).unwrap(),
    };
    serde_json::from_slice(&dispatch(state, &req, None, None, now, false).unwrap()).unwrap()
}

fn create_run(state: &mut OriginState, id: &str) -> Json {
    create_run_with_timeout(state, id, TIMEOUT)
}

fn create_run_with_timeout(state: &mut OriginState, id: &str, timeout_at: i64) -> Json {
    call(
        state,
        "promise.create",
        json!({
            "id": id,
            "timeoutAt": timeout_at,
            "param": {"data": "cGFyYW0="},
            "tags": {"workflow:target": "nats://workers"}
        }),
        NOW,
    )
}

fn acquire(state: &mut OriginState, id: &str, pid: &str, version: i32) -> i32 {
    let response = call(
        state,
        "task.acquire",
        json!({"id": id, "version": version, "pid": pid, "ttl": 60_000}),
        NOW,
    );
    assert_eq!(response["head"]["status"], 200, "{response}");
    response["data"]["task"]["version"].as_i64().unwrap() as i32
}

fn original_failure() -> Json {
    json!({"childId": "booking-1/charge", "value": {"data": "YmlsbGluZyBkZWNsaW5lZA=="}})
}

fn action(action_id: &str, target_child_id: &str) -> Json {
    json!({"actionId": action_id, "targetChildId": target_child_id})
}

fn begin(
    state: &mut OriginState,
    id: &str,
    pid: &str,
    version: i32,
    actions: Json,
    failure: Json,
) -> Json {
    call(
        state,
        "compensation.begin",
        json!({
            "id": id,
            "pid": pid,
            "version": version,
            "recordVersion": 1,
            "originalFailure": failure,
            "actions": actions,
        }),
        NOW,
    )
}

#[allow(clippy::too_many_arguments)]
fn report(
    state: &mut OriginState,
    id: &str,
    pid: &str,
    version: i32,
    action_id: &str,
    outcome: Option<&str>,
    extra: Json,
    now: i64,
) -> Json {
    let mut data = json!({
        "id": id,
        "pid": pid,
        "version": version,
        "actionId": action_id,
    });
    if let Some(outcome) = outcome {
        data["outcome"] = json!(outcome);
    }
    for (key, value) in extra.as_object().unwrap() {
        data[key] = value.clone();
    }
    call(state, "compensation.action_report", data, now)
}

fn get_compensation(state: &mut OriginState, id: &str) -> Json {
    call(state, "compensation.get", json!({"id": id}), NOW)
}

fn inspect(state: &mut OriginState, id: &str) -> Json {
    call(state, "run.inspect", json!({"id": id}), NOW)
}

fn fulfill(state: &mut OriginState, id: &str, version: i32, state_value: &str, now: i64) -> Json {
    call(
        state,
        "task.fulfill",
        json!({
            "id": id,
            "version": version,
            "action": {
                "kind": "promise.settle",
                "head": {"corrId": "fulfill", "version": VERSION},
                "data": {"id": id, "state": state_value, "value": {"data": "b3JpZ2luYWw="}}
            }
        }),
        now,
    )
}

fn resolve(
    state: &mut OriginState,
    id: &str,
    action_id: &str,
    resolution: &str,
    action_outcome: Option<&str>,
    now: i64,
) -> Json {
    resolve_with_evidence(
        state,
        id,
        action_id,
        resolution,
        action_outcome,
        "operator verified provider state",
        now,
    )
}

#[allow(clippy::too_many_arguments)]
fn resolve_with_evidence(
    state: &mut OriginState,
    id: &str,
    action_id: &str,
    resolution: &str,
    action_outcome: Option<&str>,
    evidence: &str,
    now: i64,
) -> Json {
    let mut data = json!({
        "id": id,
        "actionId": action_id,
        "resolution": resolution,
        "evidence": evidence,
    });
    if let Some(outcome) = action_outcome {
        data["actionOutcome"] = json!(outcome);
    }
    call(state, "compensation.resolve", data, now)
}

fn cancel(state: &mut OriginState, id: &str, now: i64) -> Json {
    call(
        state,
        "cancel.request",
        json!({
            "id": id,
            "cancelId": "cancel-1",
            "reason": {"version": 1, "code": "operator", "detail": "stop"},
            "requester": "tester"
        }),
        now,
    )
}

#[test]
fn compensation_capability_is_advertised() {
    assert!(EngineInfo::current()
        .capabilities
        .iter()
        .any(|capability| capability == RUN_COMPENSATION_CAPABILITY));
}

#[test]
fn begin_actions_and_root_settlement_keep_the_original_failure() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(create_run(&mut state, "booking-1")["head"]["status"], 200);
    let version = acquire(&mut state, "booking-1", "worker-a", 0);

    let begun = begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    assert_eq!(begun["head"]["status"], 200, "{begun}");
    assert_eq!(begun["data"]["created"], true);
    let record = &begun["data"]["compensation"];
    assert_eq!(record["version"], 1);
    assert_eq!(record["phase"], "declared");
    assert_eq!(record["actions"][0]["state"], "not_started");
    assert_eq!(record["actions"][0]["declarationIndex"], 0);
    assert_eq!(record["actions"][0]["order"], 0);
    let reserved = record["actions"][0]["compensationChildId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(reserved.starts_with("booking-1/compensation/"));
    assert!(durable_nats::cancellation::journal_child_form("booking-1", &reserved).is_none());

    let refused = fulfill(&mut state, "booking-1", version, "rejected", NOW + 1);
    assert_eq!(refused["head"]["status"], 409, "{refused}");
    assert_eq!(refused["data"]["code"], "compensation_open");
    assert_eq!(refused["data"]["compensation"]["phase"], "declared");
    assert_eq!(state.promises["booking-1"].state, "pending");

    let completed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("completed"),
        json!({"evidence": "provider release confirmed"}),
        NOW + 2,
    );
    assert_eq!(completed["head"]["status"], 200, "{completed}");
    assert_eq!(completed["data"]["compensation"]["phase"], "completed");
    assert_eq!(completed["data"]["compensation"]["outcome"], "completed");
    assert_eq!(completed["data"]["promise"]["state"], "rejected");
    assert_eq!(
        completed["data"]["promise"]["value"],
        json!({"data": "YmlsbGluZyBkZWNsaW5lZA=="})
    );
    assert_eq!(state.promises["booking-1"].state, "rejected");
    assert_eq!(state.tasks["booking-1"].state, "fulfilled");
    assert_eq!(
        state.compensations["booking-1"].actions[0].state,
        "completed"
    );

    let replayed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("completed"),
        json!({"evidence": "provider release confirmed"}),
        NOW + 3,
    );
    assert_eq!(replayed["head"]["status"], 200, "{replayed}");
    assert_eq!(
        replayed["data"]["compensation"]["actions"][0]["reports"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn settled_actions_replay_across_a_new_lease_version_and_reject_a_different_outcome() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    let begun = begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("refund", "booking-1/charge"),
            action("release", "booking-1/reserve")
        ]),
        original_failure(),
    );
    assert_eq!(begun["data"]["compensation"]["actions"][0]["order"], 1);
    assert_eq!(begun["data"]["compensation"]["actions"][1]["order"], 0);

    assert_eq!(
        report(
            &mut state,
            "booking-1",
            "worker-a",
            version,
            "refund",
            Some("completed"),
            json!({}),
            NOW + 1,
        )["head"]["status"],
        200
    );

    let released = call(
        &mut state,
        "task.release",
        json!({"id": "booking-1", "version": version}),
        NOW + 2,
    );
    assert_eq!(released["head"]["status"], 200, "{released}");
    let new_version = acquire(&mut state, "booking-1", "worker-b", version);
    assert!(new_version > version);

    let replay = report(
        &mut state,
        "booking-1",
        "worker-b",
        new_version,
        "refund",
        Some("completed"),
        json!({}),
        NOW + 3,
    );
    assert_eq!(replay["head"]["status"], 200, "{replay}");
    assert_eq!(
        replay["data"]["compensation"]["actions"][0]["reports"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let conflict = report(
        &mut state,
        "booking-1",
        "worker-b",
        new_version,
        "refund",
        Some("failed"),
        json!({}),
        NOW + 4,
    );
    assert_eq!(conflict["head"]["status"], 409, "{conflict}");
    assert_eq!(
        conflict["data"]["code"],
        "compensation_action_outcome_conflict"
    );
    assert_eq!(
        conflict["data"]["compensation"]["actions"][0]["outcome"],
        "completed"
    );
    assert_eq!(state.promises["booking-1"].state, "pending");
}

#[test]
fn stale_leases_are_fenced_for_action_writes() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    assert_eq!(
        call(
            &mut state,
            "task.release",
            json!({"id": "booking-1", "version": version}),
            NOW + 1,
        )["head"]["status"],
        200
    );
    let new_version = acquire(&mut state, "booking-1", "worker-b", version);

    let stale = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("completed"),
        json!({}),
        NOW + 2,
    );
    assert_eq!(stale["head"]["status"], 409, "{stale}");
    assert_eq!(stale["data"]["code"], "lease_holder_mismatch");
    assert_eq!(
        state.compensations["booking-1"].actions[0].state,
        "not_started"
    );

    let current = report(
        &mut state,
        "booking-1",
        "worker-b",
        new_version,
        "release",
        Some("completed"),
        json!({}),
        NOW + 3,
    );
    assert_eq!(current["head"]["status"], 200, "{current}");
    assert_eq!(state.promises["booking-1"].state, "rejected");
}

#[test]
fn terminal_failed_action_acknowledges_open_intervention_without_changing_record() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let failed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({
            "failure": {"childId": "booking-1/reserve", "value": {"data": "cmVsZWFzZSBmYWlsZWQ="}},
            "evidence": "provider rejected the release",
            "allowedResolutions": ["retry", "mark_failed", "mark_completed"]
        }),
        NOW + 1,
    );
    assert_eq!(failed["head"]["status"], 200, "{failed}");
    let record = &failed["data"]["compensation"];
    assert_eq!(record["phase"], "compensation_failed");
    assert_eq!(record["outcome"], "compensation_failed");
    assert_eq!(record["intervention"]["status"], "open");
    assert_eq!(record["intervention"]["actionId"], "release");
    assert_eq!(
        record["intervention"]["allowedResolutions"],
        json!(["retry", "mark_failed", "mark_completed"])
    );
    assert_eq!(record["actions"][0]["outcome"], "failed");
    assert_eq!(failed["data"]["promise"]["state"], "rejected");
    assert_eq!(
        failed["data"]["promise"]["value"],
        json!({"data": "YmlsbGluZyBkZWNsaW5lZA=="})
    );

    let inspected = inspect(&mut state, "booking-1");
    assert_eq!(inspected["data"]["reason"]["kind"], "needs_intervention");
    assert_eq!(
        inspected["data"]["reason"]["action"],
        "resolve_intervention"
    );

    let resolved = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_failed",
        None,
        NOW + 2,
    );
    assert_eq!(resolved["head"]["status"], 200, "{resolved}");
    let record = &resolved["data"]["compensation"];
    assert_eq!(record["phase"], "compensation_failed");
    assert_eq!(record["outcome"], "compensation_failed");
    assert_eq!(record["intervention"]["status"], "resolved");
    assert_eq!(record["intervention"]["resolution"], "mark_failed");
    assert_eq!(
        record["intervention"]["resolutionEvidence"],
        "operator verified provider state"
    );
    assert!(record["intervention"]["resolvedAt"].is_number(), "{record}");
    assert_eq!(
        record["intervention"]["resolutionDigest"]
            .as_str()
            .unwrap()
            .len(),
        64,
        "{record}"
    );
    assert_eq!(
        record["interventions"].as_array().unwrap().len(),
        1,
        "{record}"
    );
    assert_eq!(record["interventions"][0]["status"], "resolved");
    assert_eq!(
        record["interventions"][0]["resolutionDigest"],
        record["intervention"]["resolutionDigest"]
    );
    assert_eq!(record["actions"][0]["state"], "failed");
    assert_eq!(record["actions"][0]["outcome"], "failed");
    assert_eq!(record["actions"][0]["reports"].as_array().unwrap().len(), 1);
    assert_eq!(record["blockingActionId"], "release");
    assert_eq!(resolved["data"]["promise"]["state"], "rejected");
    assert_eq!(
        resolved["data"]["promise"]["value"],
        json!({"data": "YmlsbGluZyBkZWNsaW5lZA=="})
    );

    let inspected = inspect(&mut state, "booking-1");
    assert_eq!(inspected["data"]["reason"]["kind"], "terminal");
    assert_eq!(inspected["data"]["reason"]["action"], "none");
    assert!(inspected["data"]["reason"]["detail"]
        .as_str()
        .unwrap()
        .contains("The root retains its original failure"));
    assert_eq!(
        inspected["data"]["compensation"]["intervention"]["status"],
        "resolved"
    );
    assert_eq!(state.compensations["booking-1"].interventions.len(), 1);
}

#[test]
fn terminal_failed_action_rejects_completion_acknowledgment() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({
            "failure": {"childId": "booking-1/reserve", "value": {"data": "cmVsZWFzZSBmYWlsZWQ="}},
            "allowedResolutions": ["retry", "mark_failed", "mark_completed"]
        }),
        NOW + 1,
    );

    let completed = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_completed",
        Some("completed"),
        NOW + 2,
    );
    assert_eq!(completed["head"]["status"], 409, "{completed}");
    assert_eq!(completed["data"]["code"], "resolution_conflict");

    let changed = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_failed",
        Some("completed"),
        NOW + 3,
    );
    assert_eq!(changed["head"]["status"], 409, "{changed}");
    assert_eq!(changed["data"]["code"], "resolution_conflict");

    let bare = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_completed",
        None,
        NOW + 4,
    );
    assert_eq!(bare["head"]["status"], 409, "{bare}");
    assert_eq!(bare["data"]["code"], "resolution_conflict");
    let record = &bare["data"]["compensation"];
    assert_eq!(record["intervention"]["status"], "open");
    assert_eq!(record["actions"][0]["outcome"], "failed");
    assert_eq!(record["interventions"].as_array().unwrap().len(), 1);
}

#[test]
fn terminal_compensation_failed_refuses_retry_even_when_allowed() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({
            "failure": {"childId": "booking-1/reserve", "value": {"data": "cmVsZWFzZSBmYWlsZWQ="}},
            "allowedResolutions": ["retry", "mark_failed", "mark_completed"]
        }),
        NOW + 1,
    );

    let retry = resolve(&mut state, "booking-1", "release", "retry", None, NOW + 2);
    assert_eq!(retry["head"]["status"], 409, "{retry}");
    assert_eq!(retry["data"]["code"], "compensation_closed");
    assert_eq!(
        retry["data"]["compensation"]["intervention"]["status"],
        "open"
    );
    assert_eq!(
        retry["data"]["compensation"]["intervention"]["resolution"],
        serde_json::Value::Null
    );

    let acknowledged = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_failed",
        None,
        NOW + 3,
    );
    assert_eq!(acknowledged["head"]["status"], 200, "{acknowledged}");

    let replay = resolve(&mut state, "booking-1", "release", "retry", None, NOW + 4);
    assert_eq!(replay["head"]["status"], 409, "{replay}");
    assert_eq!(replay["data"]["code"], "compensation_closed");
    assert_eq!(
        replay["data"]["compensation"]["intervention"]["status"],
        "resolved"
    );
    assert_eq!(
        replay["data"]["compensation"]["intervention"]["resolution"],
        "mark_failed"
    );
}

#[test]
fn terminal_failed_unknown_action_requires_an_action_outcome() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("refund", "booking-1/charge"),
            action("release", "booking-1/reserve")
        ]),
        original_failure(),
    );
    let unknown = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "refund",
        Some("unknown"),
        json!({"allowedResolutions": ["mark_failed", "mark_completed"]}),
        NOW + 1,
    );
    assert_eq!(unknown["head"]["status"], 200, "{unknown}");
    assert_eq!(
        unknown["data"]["compensation"]["intervention"]["actionId"],
        "refund"
    );

    let failed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({"failure": {"value": {"data": "cmVsZWFzZQ=="}}}),
        NOW + 2,
    );
    assert_eq!(failed["head"]["status"], 200, "{failed}");
    let record = &failed["data"]["compensation"];
    assert_eq!(record["phase"], "compensation_failed");
    assert_eq!(record["outcome"], "compensation_failed");
    assert_eq!(record["intervention"]["status"], "open");
    assert_eq!(record["intervention"]["actionId"], "refund");
    assert_eq!(record["actions"][0]["state"], "unknown");
    assert_eq!(record["actions"][1]["state"], "failed");

    let missing_failed = resolve(
        &mut state,
        "booking-1",
        "refund",
        "mark_failed",
        None,
        NOW + 3,
    );
    assert_eq!(missing_failed["head"]["status"], 409, "{missing_failed}");
    assert_eq!(missing_failed["data"]["code"], "compensation_closed");

    let missing_completed = resolve(
        &mut state,
        "booking-1",
        "refund",
        "mark_completed",
        None,
        NOW + 4,
    );
    assert_eq!(
        missing_completed["head"]["status"], 409,
        "{missing_completed}"
    );
    assert_eq!(missing_completed["data"]["code"], "compensation_closed");
    let record = &missing_completed["data"]["compensation"];
    assert_eq!(record["intervention"]["status"], "open");
    assert_eq!(record["actions"][0]["state"], "unknown");
    assert_eq!(record["interventions"].as_array().unwrap().len(), 1);
}

#[test]
fn terminal_failed_unknown_action_records_failed_outcome_without_new_intervention() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("refund", "booking-1/charge"),
            action("release", "booking-1/reserve")
        ]),
        original_failure(),
    );
    report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "refund",
        Some("unknown"),
        json!({"allowedResolutions": ["mark_failed", "mark_completed"]}),
        NOW + 1,
    );
    report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({"failure": {"value": {"data": "cmVsZWFzZQ=="}}}),
        NOW + 2,
    );

    let resolved = resolve(
        &mut state,
        "booking-1",
        "refund",
        "mark_failed",
        Some("failed"),
        NOW + 3,
    );
    assert_eq!(resolved["head"]["status"], 200, "{resolved}");
    let record = &resolved["data"]["compensation"];
    assert_eq!(record["phase"], "compensation_failed");
    assert_eq!(record["outcome"], "compensation_failed");
    assert_eq!(record["intervention"]["status"], "resolved");
    assert_eq!(record["intervention"]["resolution"], "mark_failed");
    assert_eq!(record["actions"][0]["state"], "failed");
    assert_eq!(record["actions"][0]["outcome"], "failed");
    assert_eq!(record["actions"][1]["state"], "failed");
    assert_eq!(
        record["interventions"].as_array().unwrap().len(),
        1,
        "{record}"
    );
    assert_eq!(resolved["data"]["promise"]["state"], "rejected");
}

#[test]
fn terminal_failed_unknown_action_records_completed_outcome_without_new_intervention() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("refund", "booking-1/charge"),
            action("release", "booking-1/reserve")
        ]),
        original_failure(),
    );
    report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "refund",
        Some("unknown"),
        json!({"allowedResolutions": ["mark_failed", "mark_completed"]}),
        NOW + 1,
    );
    report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({"failure": {"value": {"data": "cmVsZWFzZQ=="}}}),
        NOW + 2,
    );

    let resolved = resolve(
        &mut state,
        "booking-1",
        "refund",
        "mark_completed",
        Some("completed"),
        NOW + 3,
    );
    assert_eq!(resolved["head"]["status"], 200, "{resolved}");
    let record = &resolved["data"]["compensation"];
    assert_eq!(record["phase"], "compensation_failed");
    assert_eq!(record["outcome"], "compensation_failed");
    assert_eq!(record["intervention"]["status"], "resolved");
    assert_eq!(record["intervention"]["resolution"], "mark_completed");
    assert_eq!(record["actions"][0]["state"], "completed");
    assert_eq!(record["actions"][0]["outcome"], "completed");
    assert_eq!(record["actions"][1]["state"], "failed");
    assert_eq!(
        record["interventions"].as_array().unwrap().len(),
        1,
        "{record}"
    );
    assert_eq!(resolved["data"]["promise"]["state"], "rejected");

    let inspected = inspect(&mut state, "booking-1");
    assert_eq!(inspected["data"]["reason"]["kind"], "terminal");
    assert_eq!(
        inspected["data"]["compensation"]["outcome"],
        "compensation_failed"
    );
}

#[test]
fn terminal_failed_resolution_replays_and_conflicts_by_digest() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({
            "failure": {"childId": "booking-1/reserve", "value": {"data": "cmVsZWFzZSBmYWlsZWQ="}},
            "allowedResolutions": ["mark_failed"]
        }),
        NOW + 1,
    );

    let contradicted = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_completed",
        None,
        NOW + 2,
    );
    assert_eq!(contradicted["head"]["status"], 409, "{contradicted}");
    assert_eq!(contradicted["data"]["code"], "resolution_conflict");
    assert_eq!(
        contradicted["data"]["compensation"]["intervention"]["status"],
        "open"
    );

    let acknowledged = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_failed",
        None,
        NOW + 3,
    );
    assert_eq!(acknowledged["head"]["status"], 200, "{acknowledged}");
    let replay = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_failed",
        None,
        NOW + 4,
    );
    assert_eq!(replay["head"]["status"], 200, "{replay}");
    assert_eq!(
        replay["data"]["compensation"]["intervention"]["resolutionDigest"],
        acknowledged["data"]["compensation"]["intervention"]["resolutionDigest"]
    );

    let conflict = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_completed",
        None,
        NOW + 5,
    );
    assert_eq!(conflict["head"]["status"], 409, "{conflict}");
    assert_eq!(conflict["data"]["code"], "resolution_conflict");

    let different_digest = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_failed",
        Some("failed"),
        NOW + 6,
    );
    assert_eq!(
        different_digest["head"]["status"], 409,
        "{different_digest}"
    );
    assert_eq!(different_digest["data"]["code"], "resolution_conflict");
    assert_eq!(
        different_digest["data"]["compensation"]["intervention"]["resolution"],
        "mark_failed"
    );
}

#[test]
fn suspended_compensation_refuses_root_settlement_and_inspection_names_the_wait() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let waiting = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        None,
        json!({"externalWaitId": "approval-7", "waitReason": "manual release approval"}),
        NOW + 1,
    );
    assert_eq!(waiting["head"]["status"], 200, "{waiting}");
    assert_eq!(waiting["data"]["compensation"]["phase"], "waiting");
    assert_eq!(
        waiting["data"]["compensation"]["externalWaitId"],
        "approval-7"
    );
    assert_eq!(
        waiting["data"]["compensation"]["blockingActionId"],
        "release"
    );

    let refused = fulfill(&mut state, "booking-1", version, "rejected", NOW + 2);
    assert_eq!(refused["head"]["status"], 409, "{refused}");
    assert_eq!(refused["data"]["code"], "compensation_open");

    let inspected = inspect(&mut state, "booking-1");
    assert_eq!(inspected["data"]["reason"]["kind"], "approval");
    assert_eq!(inspected["data"]["reason"]["waitId"], "approval-7");
    assert_eq!(inspected["data"]["reason"]["state"], "waiting");
    assert_eq!(inspected["data"]["compensation"]["phase"], "waiting");
    assert_eq!(
        inspected["data"]["compensation"]["blockingActionId"],
        "release"
    );

    let completed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("completed"),
        json!({}),
        NOW + 3,
    );
    assert_eq!(completed["head"]["status"], 200, "{completed}");
    assert_eq!(completed["data"]["compensation"]["phase"], "completed");
    assert_eq!(completed["data"]["promise"]["state"], "rejected");
}

#[test]
fn a_parallel_group_retains_success_when_one_action_fails() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    let begun = begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            {"actionId": "refund", "targetChildId": "booking-1/charge", "order": 0, "group": "cleanup"},
            {"actionId": "release", "targetChildId": "booking-1/reserve", "order": 0, "group": "cleanup"}
        ]),
        original_failure(),
    );
    assert_eq!(
        begun["data"]["compensation"]["actions"][0]["group"],
        "cleanup"
    );
    assert_eq!(begun["data"]["compensation"]["actions"][1]["order"], 0);

    let succeeded = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "refund",
        Some("completed"),
        json!({}),
        NOW + 1,
    );
    assert_eq!(succeeded["head"]["status"], 200, "{succeeded}");
    assert_eq!(succeeded["data"]["compensation"]["phase"], "running");

    let failed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({"failure": {"value": {"data": "cmVsZWFzZSBmYWlsZWQ="}}}),
        NOW + 2,
    );
    assert_eq!(failed["head"]["status"], 200, "{failed}");
    assert_eq!(
        failed["data"]["compensation"]["outcome"],
        "compensation_failed"
    );
    assert_eq!(
        failed["data"]["compensation"]["actions"][0]["state"],
        "completed"
    );
    assert_eq!(
        failed["data"]["compensation"]["actions"][1]["state"],
        "failed"
    );
    assert_eq!(failed["data"]["promise"]["state"], "rejected");
}

#[test]
fn nested_runs_keep_independent_compensation_scopes() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "parent");
    let child = call(
        &mut state,
        "promise.create",
        json!({
            "id": "parent/0",
            "timeoutAt": TIMEOUT,
            "param": {},
            "tags": {"workflow:target": "nats://workers", "workflow:parent": "parent"}
        }),
        NOW,
    );
    assert_eq!(child["head"]["status"], 200, "{child}");
    let parent_version = acquire(&mut state, "parent", "worker-a", 0);
    let child_version = acquire(&mut state, "parent/0", "worker-b", 0);

    let parent_begin = begin(
        &mut state,
        "parent",
        "worker-a",
        parent_version,
        json!([action("release", "parent/reserve")]),
        original_failure(),
    );
    let child_begin = begin(
        &mut state,
        "parent/0",
        "worker-b",
        child_version,
        json!([action("release", "parent/0/reserve")]),
        original_failure(),
    );
    assert_eq!(parent_begin["head"]["status"], 200, "{parent_begin}");
    assert_eq!(child_begin["head"]["status"], 200, "{child_begin}");
    assert_ne!(
        parent_begin["data"]["compensation"]["actions"][0]["compensationChildId"],
        child_begin["data"]["compensation"]["actions"][0]["compensationChildId"]
    );
    assert_eq!(state.compensations.len(), 2);

    let child_done = report(
        &mut state,
        "parent/0",
        "worker-b",
        child_version,
        "release",
        Some("completed"),
        json!({}),
        NOW + 1,
    );
    assert_eq!(child_done["head"]["status"], 200, "{child_done}");
    assert_eq!(state.promises["parent/0"].state, "rejected");
    assert_eq!(state.promises["parent"].state, "pending");
    assert_eq!(state.compensations["parent"].phase, "declared");
}

#[test]
fn unknown_action_outcome_is_not_completion_and_can_be_resolved() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let unknown = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("unknown"),
        json!({
            "evidence": "worker stopped after the provider call",
            "allowedResolutions": ["mark_completed", "mark_failed"]
        }),
        NOW + 1,
    );
    assert_eq!(unknown["head"]["status"], 200, "{unknown}");
    assert_eq!(
        unknown["data"]["compensation"]["phase"],
        "needs_intervention"
    );
    assert!(unknown["data"]["compensation"]["outcome"].is_null());
    assert_eq!(unknown["data"]["promise"]["state"], "pending");
    assert_eq!(
        unknown["data"]["compensation"]["intervention"]["status"],
        "open"
    );

    let replay = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("unknown"),
        json!({}),
        NOW + 2,
    );
    assert_eq!(replay["head"]["status"], 200, "{replay}");
    let conflict = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("completed"),
        json!({}),
        NOW + 3,
    );
    assert_eq!(conflict["head"]["status"], 409, "{conflict}");
    assert_eq!(state.promises["booking-1"].state, "pending");

    let resolved = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_completed",
        Some("completed"),
        NOW + 4,
    );
    assert_eq!(resolved["head"]["status"], 200, "{resolved}");
    assert_eq!(resolved["data"]["compensation"]["phase"], "completed");
    assert_eq!(resolved["data"]["promise"]["state"], "rejected");
    assert_eq!(
        resolved["data"]["promise"]["value"],
        json!({"data": "YmlsbGluZyBkZWNsaW5lZA=="})
    );
    assert_eq!(
        resolved["data"]["compensation"]["actions"][0]["reports"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn cancellation_during_compensation_interrupts_and_fences_late_writes() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("refund", "booking-1/charge"),
            action("release", "booking-1/reserve"),
            action("notify", "booking-1/notify")
        ]),
        original_failure(),
    );
    report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "refund",
        Some("completed"),
        json!({}),
        NOW + 1,
    );
    report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        None,
        json!({"externalWaitId": "approval-7", "waitReason": "manual release"}),
        NOW + 2,
    );

    let canceled = cancel(&mut state, "booking-1", NOW + 3);
    assert_eq!(canceled["head"]["status"], 200, "{canceled}");
    let retained = get_compensation(&mut state, "booking-1");
    let record = &retained["data"]["compensation"];
    assert_eq!(record["phase"], "interrupted");
    assert_eq!(record["outcome"], "interrupted");
    assert_eq!(record["actions"][0]["state"], "completed");
    assert_eq!(record["actions"][1]["state"], "unknown");
    assert_eq!(record["actions"][2]["state"], "not_started");
    assert_eq!(canceled["data"]["promise"]["state"], "rejected_canceled");

    let late = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "notify",
        Some("completed"),
        json!({}),
        NOW + 4,
    );
    assert_eq!(late["head"]["status"], 409, "{late}");
    assert_eq!(late["data"]["code"], "compensation_closed");

    let inspected = inspect(&mut state, "booking-1");
    assert_eq!(inspected["data"]["reason"]["kind"], "interrupted");
    assert!(inspected["data"]["reason"]["detail"]
        .as_str()
        .unwrap()
        .contains("Do not treat this run as cleanly rolled back"));
    assert_eq!(inspected["data"]["compensation"]["outcome"], "interrupted");
}

#[test]
fn compensation_finishing_before_cancellation_keeps_the_terminal_winner() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let done = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("completed"),
        json!({}),
        NOW + 1,
    );
    assert_eq!(done["data"]["compensation"]["outcome"], "completed");
    assert_eq!(done["data"]["promise"]["state"], "rejected");

    let canceled = cancel(&mut state, "booking-1", NOW + 2);
    assert_eq!(canceled["head"]["status"], 200, "{canceled}");
    assert_eq!(
        canceled["data"]["cancellation"]["winner"],
        "completed_before_cancel"
    );
    assert_eq!(canceled["data"]["promise"]["state"], "rejected");
    assert_eq!(
        get_compensation(&mut state, "booking-1")["data"]["compensation"]["outcome"],
        "completed"
    );
}

#[test]
fn begin_is_idempotent_and_rejects_a_different_plan() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    let first = begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let retry = begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    assert_eq!(retry["head"]["status"], 200, "{retry}");
    assert_eq!(retry["data"]["created"], false);
    assert_eq!(retry["data"]["compensation"], first["data"]["compensation"]);

    let conflict = begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("refund", "booking-1/charge")]),
        original_failure(),
    );
    assert_eq!(conflict["head"]["status"], 409, "{conflict}");
    assert_eq!(conflict["data"]["code"], "compensation_plan_conflict");
    assert_eq!(
        conflict["data"]["compensation"]["actions"][0]["actionId"],
        "release"
    );
}

#[test]
fn unsupported_versions_and_bounds_are_rejected() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    let unsupported = call(
        &mut state,
        "compensation.begin",
        json!({
            "id": "booking-1",
            "pid": "worker-a",
            "version": version,
            "recordVersion": 2,
            "originalFailure": original_failure(),
            "actions": [action("release", "booking-1/reserve")]
        }),
        NOW,
    );
    assert_eq!(unsupported["head"]["status"], 400, "{unsupported}");
    assert_eq!(
        unsupported["data"]["code"],
        "unsupported_compensation_version"
    );

    let long_id = "a".repeat(257);
    let too_long = begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action(&long_id, "booking-1/reserve")]),
        original_failure(),
    );
    assert_eq!(too_long["head"]["status"], 400, "{too_long}");

    let too_many: Vec<Json> = (0..257)
        .map(|index| action(&format!("action-{index}"), "booking-1/reserve"))
        .collect();
    let too_many = begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!(too_many),
        original_failure(),
    );
    assert_eq!(too_many["head"]["status"], 400, "{too_many}");

    let begun = begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    assert_eq!(begun["head"]["status"], 200, "{begun}");
    state.compensations.get_mut("booking-1").unwrap().version = 2;
    let stored_unsupported = get_compensation(&mut state, "booking-1");
    assert_eq!(
        stored_unsupported["head"]["status"], 400,
        "{stored_unsupported}"
    );
    assert_eq!(
        stored_unsupported["data"]["code"],
        "unsupported_compensation_version"
    );
}

#[test]
fn evidence_and_resolution_bounds_count_utf8_bytes() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let response = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("completed"),
        json!({"evidence": "x".repeat(2049)}),
        NOW + 1,
    );
    assert_eq!(response["head"]["status"], 400, "{response}");

    let open = call(
        &mut state,
        "compensation.intervention_open",
        json!({
            "id": "booking-1",
            "pid": "worker-a",
            "version": version,
            "actionId": "release",
            "allowedResolutions": ["x".repeat(65)],
            "failure": {"value": {"data": ""}}
        }),
        NOW + 2,
    );
    assert_eq!(open["head"]["status"], 400, "{open}");

    let no_null = call(
        &mut state,
        "compensation.intervention_open",
        json!({
            "id": "booking-1",
            "pid": "worker-a",
            "version": version,
            "actionId": "release",
            "allowedResolutions": ["mark_completed"],
            "failure": {"value": {"data": ""}},
            "evidence": "bad\u{0}evidence"
        }),
        NOW + 3,
    );
    assert_eq!(no_null["head"]["status"], 400, "{no_null}");
}

#[test]
fn a_stale_lease_version_from_the_same_worker_is_fenced() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    assert_eq!(
        call(
            &mut state,
            "task.release",
            json!({"id": "booking-1", "version": version}),
            NOW + 1,
        )["head"]["status"],
        200
    );
    let new_version = acquire(&mut state, "booking-1", "worker-a", version);
    assert!(new_version > version);

    let stale = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("completed"),
        json!({}),
        NOW + 2,
    );
    assert_eq!(stale["head"]["status"], 409, "{stale}");
    assert_eq!(stale["data"]["code"], "lease_holder_mismatch");
    assert_eq!(
        state.compensations["booking-1"].actions[0].state,
        "not_started"
    );

    let current = report(
        &mut state,
        "booking-1",
        "worker-a",
        new_version,
        "release",
        Some("completed"),
        json!({}),
        NOW + 3,
    );
    assert_eq!(current["head"]["status"], 200, "{current}");
}

#[test]
fn a_resolution_outside_the_allowed_list_is_rejected() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let unknown = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("unknown"),
        json!({
            "evidence": "worker stopped after the provider call",
            "allowedResolutions": ["mark_failed"]
        }),
        NOW + 1,
    );
    assert_eq!(unknown["head"]["status"], 200, "{unknown}");

    let refused = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_completed",
        Some("completed"),
        NOW + 2,
    );
    assert_eq!(refused["head"]["status"], 400, "{refused}");
    assert_eq!(refused["data"]["code"], "invalid_resolution");
    assert_eq!(
        refused["data"]["compensation"]["phase"],
        "needs_intervention"
    );
    assert_eq!(
        refused["data"]["compensation"]["intervention"]["status"],
        "open"
    );
    assert_eq!(state.compensations["booking-1"].actions[0].state, "unknown");
    assert_eq!(state.promises["booking-1"].state, "pending");

    let allowed = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_failed",
        Some("failed"),
        NOW + 3,
    );
    assert_eq!(allowed["head"]["status"], 200, "{allowed}");
}

#[test]
fn unknown_action_outcome_resolution_is_rejected_on_a_live_record() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let unknown = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("unknown"),
        json!({"allowedResolutions": ["mark_failed"]}),
        NOW + 1,
    );
    assert_eq!(unknown["head"]["status"], 200, "{unknown}");

    let rejected = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_failed",
        Some("unknown"),
        NOW + 2,
    );
    assert_eq!(rejected["head"]["status"], 400, "{rejected}");
    assert_eq!(rejected["data"]["code"], "invalid_resolution");
    assert_eq!(
        rejected["data"]["compensation"]["intervention"]["status"],
        "open"
    );
    assert_eq!(
        rejected["data"]["compensation"]["actions"][0]["state"],
        "unknown"
    );
}

#[test]
fn unknown_action_outcome_resolution_is_rejected_on_a_completed_record() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let completed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("completed"),
        json!({}),
        NOW + 1,
    );
    assert_eq!(completed["head"]["status"], 200, "{completed}");
    assert_eq!(completed["data"]["compensation"]["phase"], "completed");

    let rejected = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_completed",
        Some("unknown"),
        NOW + 2,
    );
    assert_eq!(rejected["head"]["status"], 400, "{rejected}");
    assert_eq!(rejected["data"]["code"], "invalid_resolution");
    assert_eq!(rejected["data"]["compensation"]["phase"], "completed");
    assert_eq!(
        rejected["data"]["compensation"]["actions"][0]["outcome"],
        "completed"
    );
}

#[test]
fn unknown_action_outcome_resolution_is_rejected_on_an_interrupted_record() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let started = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        None,
        json!({}),
        NOW + 1,
    );
    assert_eq!(started["head"]["status"], 200, "{started}");
    assert_eq!(
        cancel(&mut state, "booking-1", NOW + 2)["head"]["status"],
        200
    );

    let rejected = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_failed",
        Some("unknown"),
        NOW + 3,
    );
    assert_eq!(rejected["head"]["status"], 400, "{rejected}");
    assert_eq!(rejected["data"]["code"], "invalid_resolution");
    assert_eq!(rejected["data"]["compensation"]["phase"], "interrupted");
}

#[test]
fn open_compensation_fences_direct_and_fenced_root_settlement() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    let begun = begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    assert_eq!(begun["head"]["status"], 200, "{begun}");

    let direct = call(
        &mut state,
        "promise.settle",
        json!({
            "id": "booking-1",
            "state": "resolved",
            "value": {"data": "b3BlcmF0b3I="}
        }),
        NOW + 1,
    );
    assert_eq!(direct["head"]["status"], 409, "{direct}");
    assert_eq!(direct["data"]["code"], "compensation_open");
    assert_eq!(direct["data"]["compensation"]["id"], "booking-1");
    assert_eq!(state.promises["booking-1"].state, "pending");

    create_run(&mut state, "booking-2");
    let other_version = acquire(&mut state, "booking-2", "worker-b", 0);
    let fenced = call(
        &mut state,
        "task.fence",
        json!({
            "id": "booking-2",
            "version": other_version,
            "action": {
                "kind": "promise.settle",
                "head": {"corrId": "fence-settle", "version": VERSION},
                "data": {
                    "id": "booking-1",
                    "state": "resolved",
                    "value": {"data": "b3BlcmF0b3I="}
                }
            }
        }),
        NOW + 2,
    );
    assert_eq!(fenced["head"]["status"], 200, "{fenced}");
    assert_eq!(fenced["data"]["action"]["head"]["status"], 409, "{fenced}");
    assert_eq!(
        fenced["data"]["action"]["data"]["code"],
        "compensation_open"
    );
    assert_eq!(
        fenced["data"]["action"]["data"]["compensation"]["id"],
        "booking-1"
    );
    assert_eq!(state.promises["booking-1"].state, "pending");
}

#[test]
fn root_timeout_interrupts_open_compensation_and_fences_writes() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_run_with_timeout(&mut state, "booking-1", NOW + 10)["head"]["status"],
        200
    );
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    let begun = begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("refund", "booking-1/charge"),
            action("release", "booking-1/reserve"),
            action("notify", "booking-1/notify")
        ]),
        original_failure(),
    );
    assert_eq!(begun["head"]["status"], 200, "{begun}");
    assert_eq!(
        report(
            &mut state,
            "booking-1",
            "worker-a",
            version,
            "refund",
            Some("completed"),
            json!({}),
            NOW + 1,
        )["head"]["status"],
        200
    );
    assert_eq!(
        report(
            &mut state,
            "booking-1",
            "worker-a",
            version,
            "release",
            None,
            json!({}),
            NOW + 2,
        )["head"]["status"],
        200
    );

    let timed_out = call(
        &mut state,
        "compensation.get",
        json!({"id": "booking-1"}),
        NOW + 11,
    );
    assert_eq!(timed_out["head"]["status"], 200, "{timed_out}");
    let record = &timed_out["data"]["compensation"];
    assert_eq!(record["phase"], "interrupted");
    assert_eq!(record["outcome"], "interrupted");
    assert_eq!(record["actions"][0]["state"], "completed");
    assert_eq!(record["actions"][1]["state"], "unknown");
    assert_eq!(record["actions"][2]["state"], "not_started");
    assert_eq!(timed_out["data"]["promise"]["state"], "rejected_timedout");

    let late = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "notify",
        Some("completed"),
        json!({}),
        NOW + 11,
    );
    assert_eq!(late["head"]["status"], 409, "{late}");
    assert_eq!(late["data"]["code"], "compensation_closed");

    let inspected = inspect(&mut state, "booking-1");
    assert_eq!(inspected["data"]["reason"]["kind"], "interrupted");
    assert_eq!(inspected["data"]["reason"]["state"], "interrupted");
}

#[test]
fn resolved_intervention_allows_a_fresh_intervention_and_retains_history() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    let begun = begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("refund", "booking-1/charge"),
            action("release", "booking-1/reserve")
        ]),
        original_failure(),
    );
    assert_eq!(begun["head"]["status"], 200, "{begun}");
    for (action_id, at) in [("refund", NOW + 1), ("release", NOW + 2)] {
        let unknown = report(
            &mut state,
            "booking-1",
            "worker-a",
            version,
            action_id,
            Some("unknown"),
            json!({"allowedResolutions": ["mark_completed", "mark_failed"]}),
            at,
        );
        assert_eq!(unknown["head"]["status"], 200, "{unknown}");
    }

    let resolved = resolve(
        &mut state,
        "booking-1",
        "refund",
        "mark_completed",
        Some("completed"),
        NOW + 3,
    );
    assert_eq!(resolved["head"]["status"], 200, "{resolved}");
    let record = &resolved["data"]["compensation"];
    assert_eq!(record["intervention"]["actionId"], "release");
    assert_eq!(record["intervention"]["status"], "open");
    let history = record["interventions"].as_array().unwrap();
    assert_eq!(history.len(), 2, "{record}");
    assert_eq!(history[0]["actionId"], "refund");
    assert_eq!(history[0]["status"], "resolved");
    assert_eq!(history[1]["actionId"], "release");
    assert_eq!(history[1]["status"], "open");
    assert_eq!(resolved["data"]["promise"]["state"], "pending");

    let replay = resolve(
        &mut state,
        "booking-1",
        "refund",
        "mark_completed",
        Some("completed"),
        NOW + 4,
    );
    assert_eq!(replay["head"]["status"], 200, "{replay}");
    assert_eq!(
        replay["data"]["compensation"]["intervention"]["actionId"],
        "release"
    );
    assert_eq!(
        replay["data"]["compensation"]["intervention"]["status"],
        "open"
    );
    assert_eq!(
        replay["data"]["compensation"]["interventions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let completed = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_completed",
        Some("completed"),
        NOW + 5,
    );
    assert_eq!(completed["head"]["status"], 200, "{completed}");
    assert_eq!(completed["data"]["compensation"]["phase"], "completed");
    assert_eq!(completed["data"]["promise"]["state"], "rejected");
    assert_eq!(
        completed["data"]["compensation"]["interventions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn resolution_replay_precedes_a_later_intervention_for_the_same_action() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let first_unknown = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("unknown"),
        json!({"allowedResolutions": ["retry", "mark_failed"]}),
        NOW + 1,
    );
    assert_eq!(first_unknown["head"]["status"], 200, "{first_unknown}");
    assert_eq!(
        first_unknown["data"]["compensation"]["interventions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let authorized = resolve(&mut state, "booking-1", "release", "retry", None, NOW + 2);
    assert_eq!(authorized["head"]["status"], 200, "{authorized}");
    assert_eq!(
        authorized["data"]["compensation"]["intervention"]["status"],
        "resolved"
    );
    assert_eq!(authorized["data"]["compensation"]["phase"], "running");

    let second_unknown = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("unknown"),
        json!({
            "evidence": "worker still cannot prove the effect",
            "allowedResolutions": ["retry", "mark_failed"]
        }),
        NOW + 3,
    );
    assert_eq!(second_unknown["head"]["status"], 200, "{second_unknown}");
    assert_eq!(
        second_unknown["data"]["compensation"]["phase"],
        "needs_intervention"
    );
    assert_eq!(
        second_unknown["data"]["compensation"]["interventions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let replay = resolve(&mut state, "booking-1", "release", "retry", None, NOW + 4);
    assert_eq!(replay["head"]["status"], 200, "{replay}");
    let record = &replay["data"]["compensation"];
    assert_eq!(record["phase"], "needs_intervention");
    assert_eq!(record["intervention"]["actionId"], "release");
    assert_eq!(record["intervention"]["status"], "open");
    assert_eq!(record["interventions"].as_array().unwrap().len(), 2);
    assert_eq!(record["interventions"][0]["status"], "resolved");
    assert_eq!(record["interventions"][1]["status"], "open");
    assert_eq!(record["actions"][0]["reports"].as_array().unwrap().len(), 2);

    let resolved = resolve_with_evidence(
        &mut state,
        "booking-1",
        "release",
        "retry",
        None,
        "operator confirmed the retry path",
        NOW + 5,
    );
    assert_eq!(resolved["head"]["status"], 200, "{resolved}");
    let record = &resolved["data"]["compensation"];
    assert_eq!(record["intervention"]["status"], "resolved");
    assert_eq!(record["interventions"][1]["status"], "resolved");
    assert_eq!(record["phase"], "running");
}

#[test]
fn completed_resolution_replay_returns_the_retained_record() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let unknown = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("unknown"),
        json!({}),
        NOW + 1,
    );
    assert_eq!(unknown["head"]["status"], 200, "{unknown}");
    let resolved = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_completed",
        Some("completed"),
        NOW + 2,
    );
    assert_eq!(resolved["head"]["status"], 200, "{resolved}");
    assert_eq!(resolved["data"]["compensation"]["phase"], "completed");

    let replay = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_completed",
        Some("completed"),
        NOW + 3,
    );
    assert_eq!(replay["head"]["status"], 200, "{replay}");
    assert_eq!(
        replay["data"]["compensation"],
        resolved["data"]["compensation"]
    );

    let different = resolve_with_evidence(
        &mut state,
        "booking-1",
        "release",
        "mark_completed",
        Some("completed"),
        "operator supplied different evidence",
        NOW + 4,
    );
    assert_eq!(different["head"]["status"], 409, "{different}");
    assert_eq!(different["data"]["code"], "compensation_closed");
}

#[test]
fn interrupted_resolution_replay_returns_the_retained_record() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let unknown = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("unknown"),
        json!({"allowedResolutions": ["retry", "mark_failed"]}),
        NOW + 1,
    );
    assert_eq!(unknown["head"]["status"], 200, "{unknown}");
    let resolved = resolve(&mut state, "booking-1", "release", "retry", None, NOW + 2);
    assert_eq!(resolved["head"]["status"], 200, "{resolved}");
    assert_eq!(
        resolved["data"]["compensation"]["intervention"]["status"],
        "resolved"
    );
    assert_eq!(
        cancel(&mut state, "booking-1", NOW + 3)["head"]["status"],
        200
    );
    let interrupted = get_compensation(&mut state, "booking-1");
    assert_eq!(interrupted["data"]["compensation"]["phase"], "interrupted");

    let replay = resolve(&mut state, "booking-1", "release", "retry", None, NOW + 4);
    assert_eq!(replay["head"]["status"], 200, "{replay}");
    assert_eq!(
        replay["data"]["compensation"],
        interrupted["data"]["compensation"]
    );

    let different = resolve_with_evidence(
        &mut state,
        "booking-1",
        "release",
        "retry",
        None,
        "operator supplied different evidence",
        NOW + 5,
    );
    assert_eq!(different["head"]["status"], 409, "{different}");
    assert_eq!(different["data"]["code"], "compensation_closed");
}

#[test]
fn resolution_without_outcome_authorizes_one_worker_settlement() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let unknown = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("unknown"),
        json!({"allowedResolutions": ["retry", "mark_completed"]}),
        NOW + 1,
    );
    assert_eq!(unknown["head"]["status"], 200, "{unknown}");

    let resolved = resolve(&mut state, "booking-1", "release", "retry", None, NOW + 2);
    assert_eq!(resolved["head"]["status"], 200, "{resolved}");
    assert_eq!(
        resolved["data"]["compensation"]["intervention"]["status"],
        "resolved"
    );
    assert_eq!(
        resolved["data"]["compensation"]["actions"][0]["state"],
        "unknown"
    );
    assert_eq!(
        resolved["data"]["compensation"]["actions"][0]["outcome"],
        "unknown"
    );
    assert_eq!(resolved["data"]["compensation"]["phase"], "running");

    let completed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("completed"),
        json!({"evidence": "worker confirmed the provider effect"}),
        NOW + 3,
    );
    assert_eq!(completed["head"]["status"], 200, "{completed}");
    assert_eq!(completed["data"]["compensation"]["phase"], "completed");
    assert_eq!(
        completed["data"]["compensation"]["actions"][0]["outcome"],
        "completed"
    );
    assert_eq!(
        completed["data"]["compensation"]["actions"][0]["reports"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(completed["data"]["promise"]["state"], "rejected");

    let replay = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("completed"),
        json!({}),
        NOW + 4,
    );
    assert_eq!(replay["head"]["status"], 200, "{replay}");
    assert_eq!(
        replay["data"]["compensation"]["actions"][0]["reports"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let conflict = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({}),
        NOW + 5,
    );
    assert_eq!(conflict["head"]["status"], 409, "{conflict}");
    assert_eq!(conflict["data"]["code"], "compensation_closed");
}

#[test]
fn interrupted_late_report_with_a_different_outcome_is_compensation_closed() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let started = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        None,
        json!({}),
        NOW + 1,
    );
    assert_eq!(started["head"]["status"], 200, "{started}");
    assert_eq!(started["data"]["compensation"]["phase"], "running");
    assert_eq!(
        cancel(&mut state, "booking-1", NOW + 2)["head"]["status"],
        200
    );

    let interrupted = get_compensation(&mut state, "booking-1");
    let record = &interrupted["data"]["compensation"];
    assert_eq!(record["phase"], "interrupted");
    assert_eq!(record["actions"][0]["state"], "unknown");
    assert_eq!(record["actions"][0]["outcome"], "unknown");

    let replay = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("unknown"),
        json!({}),
        NOW + 3,
    );
    assert_eq!(replay["head"]["status"], 200, "{replay}");
    assert_eq!(
        replay["data"]["compensation"]["actions"][0]["reports"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let late = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("completed"),
        json!({}),
        NOW + 4,
    );
    assert_eq!(late["head"]["status"], 409, "{late}");
    assert_eq!(late["data"]["code"], "compensation_closed");
    assert_eq!(
        late["data"]["compensation"]["actions"][0]["state"],
        "unknown"
    );
}

#[test]
fn terminal_failed_identical_unknown_report_replays_without_mutation() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("refund", "booking-1/charge"),
            action("release", "booking-1/reserve")
        ]),
        original_failure(),
    );
    let unknown = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "refund",
        Some("unknown"),
        json!({"allowedResolutions": ["retry", "mark_failed"]}),
        NOW + 1,
    );
    assert_eq!(unknown["head"]["status"], 200, "{unknown}");
    let authorized = resolve(&mut state, "booking-1", "refund", "retry", None, NOW + 2);
    assert_eq!(authorized["head"]["status"], 200, "{authorized}");
    let failed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({"failure": {"value": {"data": "cmVsZWFzZQ=="}}}),
        NOW + 3,
    );
    assert_eq!(failed["head"]["status"], 200, "{failed}");
    assert_eq!(
        failed["data"]["compensation"]["phase"],
        "compensation_failed"
    );
    assert_eq!(
        failed["data"]["compensation"]["intervention"]["actionId"],
        "release"
    );

    let replay = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "refund",
        Some("unknown"),
        json!({}),
        NOW + 4,
    );
    assert_eq!(replay["head"]["status"], 200, "{replay}");
    assert_eq!(
        replay["data"]["compensation"],
        failed["data"]["compensation"]
    );
}

#[test]
fn a_further_unknown_report_after_authorization_opens_a_fresh_intervention() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("unknown"),
        json!({"allowedResolutions": ["retry", "mark_failed"]}),
        NOW + 1,
    );
    assert_eq!(
        resolve(&mut state, "booking-1", "release", "retry", None, NOW + 2,)["head"]["status"],
        200
    );

    let unknown = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("unknown"),
        json!({
            "evidence": "worker still cannot prove the effect",
            "allowedResolutions": ["retry", "mark_failed"]
        }),
        NOW + 3,
    );
    assert_eq!(unknown["head"]["status"], 200, "{unknown}");
    let record = &unknown["data"]["compensation"];
    assert_eq!(record["phase"], "needs_intervention");
    assert_eq!(record["intervention"]["actionId"], "release");
    assert_eq!(record["intervention"]["status"], "open");
    assert_eq!(record["actions"][0]["reports"].as_array().unwrap().len(), 2);
    let history = record["interventions"].as_array().unwrap();
    assert_eq!(history.len(), 2, "{record}");
    assert_eq!(history[0]["status"], "resolved");
    assert_eq!(history[1]["status"], "open");

    let resolved_again = resolve_with_evidence(
        &mut state,
        "booking-1",
        "release",
        "retry",
        None,
        "operator confirmed the retry path",
        NOW + 4,
    );
    assert_eq!(resolved_again["head"]["status"], 200, "{resolved_again}");
    let record = &resolved_again["data"]["compensation"];
    assert_eq!(record["intervention"]["status"], "resolved");
    assert_eq!(record["interventions"][1]["status"], "resolved", "{record}");

    let completed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("completed"),
        json!({}),
        NOW + 5,
    );
    assert_eq!(completed["head"]["status"], 200, "{completed}");
    assert_eq!(completed["data"]["compensation"]["phase"], "completed");
}

#[test]
fn wait_and_blocking_state_follow_each_action() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("refund", "booking-1/charge"),
            action("release", "booking-1/reserve")
        ]),
        original_failure(),
    );
    assert_eq!(
        report(
            &mut state,
            "booking-1",
            "worker-a",
            version,
            "refund",
            None,
            json!({"externalWaitId": "approval-a", "waitReason": "refund approval"}),
            NOW + 1,
        )["head"]["status"],
        200
    );
    assert_eq!(
        report(
            &mut state,
            "booking-1",
            "worker-a",
            version,
            "release",
            None,
            json!({}),
            NOW + 2,
        )["head"]["status"],
        200
    );
    let completed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("completed"),
        json!({}),
        NOW + 3,
    );
    assert_eq!(completed["head"]["status"], 200, "{completed}");
    let record = &completed["data"]["compensation"];
    assert_eq!(record["phase"], "waiting");
    assert_eq!(record["blockingActionId"], "refund");
    assert_eq!(record["externalWaitId"], "approval-a");
    assert_eq!(record["waitReason"], "refund approval");
    assert_eq!(record["actions"][0]["externalWaitId"], "approval-a");

    let progressed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "refund",
        None,
        json!({}),
        NOW + 4,
    );
    assert_eq!(progressed["head"]["status"], 200, "{progressed}");
    let record = &progressed["data"]["compensation"];
    assert_eq!(record["phase"], "running");
    assert_eq!(record["blockingActionId"], "refund");
    assert!(record["externalWaitId"].is_null(), "{record}");
    assert!(record["waitReason"].is_null(), "{record}");
    assert!(record["actions"][0]["externalWaitId"].is_null(), "{record}");

    create_run(&mut state, "solo");
    let solo_version = acquire(&mut state, "solo", "worker-b", 0);
    begin(
        &mut state,
        "solo",
        "worker-b",
        solo_version,
        json!([action("release", "solo/reserve")]),
        original_failure(),
    );
    let waiting = report(
        &mut state,
        "solo",
        "worker-b",
        solo_version,
        "release",
        None,
        json!({"externalWaitId": "approval-solo"}),
        NOW + 5,
    );
    assert_eq!(waiting["data"]["compensation"]["phase"], "waiting");
    let running = report(
        &mut state,
        "solo",
        "worker-b",
        solo_version,
        "release",
        None,
        json!({}),
        NOW + 6,
    );
    assert_eq!(running["head"]["status"], 200, "{running}");
    assert_eq!(running["data"]["compensation"]["phase"], "running");
    assert!(running["data"]["compensation"]["externalWaitId"].is_null());
}

#[test]
fn needs_intervention_wait_comes_from_the_intervention_action() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("refund", "booking-1/charge"),
            action("release", "booking-1/reserve")
        ]),
        original_failure(),
    );
    let waiting = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "refund",
        None,
        json!({"externalWaitId": "approval-refund", "waitReason": "refund approval"}),
        NOW + 1,
    );
    assert_eq!(waiting["head"]["status"], 200, "{waiting}");

    let unknown = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("unknown"),
        json!({"externalWaitId": "approval-release", "waitReason": "release approval"}),
        NOW + 2,
    );
    assert_eq!(unknown["head"]["status"], 200, "{unknown}");
    let record = &unknown["data"]["compensation"];
    assert_eq!(record["phase"], "needs_intervention");
    assert_eq!(record["blockingActionId"], "release");
    assert_eq!(record["externalWaitId"], "approval-release");
    assert_eq!(record["waitReason"], "release approval");
    assert_eq!(record["intervention"]["actionId"], "release");
    assert_eq!(record["intervention"]["externalWaitId"], "approval-release");
    assert_eq!(record["actions"][0]["externalWaitId"], "approval-refund");
    assert_eq!(record["actions"][0]["waitReason"], "refund approval");
    assert_eq!(record["actions"][1]["externalWaitId"], "approval-release");
    assert_eq!(record["actions"][1]["waitReason"], "release approval");
}

#[test]
fn terminal_failed_blocking_action_follows_the_open_intervention() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("refund", "booking-1/charge"),
            action("release", "booking-1/reserve")
        ]),
        original_failure(),
    );
    let unknown = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "refund",
        Some("unknown"),
        json!({"allowedResolutions": ["mark_failed", "mark_completed"]}),
        NOW + 1,
    );
    assert_eq!(unknown["head"]["status"], 200, "{unknown}");
    assert_eq!(
        unknown["data"]["compensation"]["blockingActionId"],
        "refund"
    );

    let failed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({"failure": {"value": {"data": "cmVsZWFzZQ=="}}}),
        NOW + 2,
    );
    assert_eq!(failed["head"]["status"], 200, "{failed}");
    let record = &failed["data"]["compensation"];
    assert_eq!(record["phase"], "compensation_failed");
    assert_eq!(record["intervention"]["actionId"], "refund");
    assert_eq!(record["intervention"]["status"], "open");
    assert_eq!(record["blockingActionId"], "refund");

    let inspected = inspect(&mut state, "booking-1");
    assert_eq!(inspected["data"]["reason"]["kind"], "needs_intervention");
    assert_eq!(inspected["data"]["reason"]["childId"], "booking-1/charge");
    assert_eq!(
        inspected["data"]["reason"]["function"],
        record["actions"][0]["compensationChildId"]
    );
}

#[test]
fn an_open_intervention_keeps_progress_reports_in_needs_intervention() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("refund", "booking-1/charge"),
            action("release", "booking-1/reserve")
        ]),
        original_failure(),
    );
    let unknown = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "refund",
        Some("unknown"),
        json!({}),
        NOW + 1,
    );
    assert_eq!(unknown["head"]["status"], 200, "{unknown}");

    let waiting = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        None,
        json!({"externalWaitId": "approval-b", "waitReason": "release approval"}),
        NOW + 2,
    );
    assert_eq!(waiting["head"]["status"], 200, "{waiting}");
    assert_eq!(
        waiting["data"]["compensation"]["phase"],
        "needs_intervention"
    );
    assert_eq!(
        waiting["data"]["compensation"]["intervention"]["status"],
        "open"
    );
    let inspected = inspect(&mut state, "booking-1");
    assert_eq!(inspected["data"]["reason"]["kind"], "needs_intervention");
    assert_eq!(inspected["data"]["reason"]["state"], "needs_intervention");
}

#[test]
fn completed_and_interrupted_records_refuse_every_resolution() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("unknown"),
        json!({}),
        NOW + 1,
    );
    cancel(&mut state, "booking-1", NOW + 2);
    let interrupted = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_completed",
        Some("completed"),
        NOW + 3,
    );
    assert_eq!(interrupted["head"]["status"], 409, "{interrupted}");
    assert_eq!(interrupted["data"]["code"], "compensation_closed");
    assert_eq!(
        interrupted["data"]["compensation"]["actions"][0]["state"],
        "unknown"
    );

    create_run(&mut state, "booking-2");
    let completed_version = acquire(&mut state, "booking-2", "worker-b", 0);
    begin(
        &mut state,
        "booking-2",
        "worker-b",
        completed_version,
        json!([action("release", "booking-2/reserve")]),
        original_failure(),
    );
    report(
        &mut state,
        "booking-2",
        "worker-b",
        completed_version,
        "release",
        Some("completed"),
        json!({}),
        NOW + 4,
    );
    let completed = resolve(
        &mut state,
        "booking-2",
        "release",
        "mark_completed",
        Some("completed"),
        NOW + 5,
    );
    assert_eq!(completed["head"]["status"], 409, "{completed}");
    assert_eq!(completed["data"]["code"], "compensation_closed");
}

#[test]
fn empty_actions_use_the_invalid_plan_code_without_writing_a_record() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    let empty = begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([]),
        original_failure(),
    );
    assert_eq!(empty["head"]["status"], 400, "{empty}");
    assert_eq!(empty["data"]["code"], "invalid_compensation_plan");
    assert!(state.compensations.is_empty());
}

#[test]
fn duplicate_action_ids_use_the_invalid_plan_code() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    let duplicate = begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("release", "booking-1/reserve"),
            action("release", "booking-1/other")
        ]),
        original_failure(),
    );
    assert_eq!(duplicate["head"]["status"], 400, "{duplicate}");
    assert_eq!(duplicate["data"]["code"], "invalid_compensation_plan");
    assert!(state.compensations.is_empty());
}

fn open_operator_step(
    state: &mut OriginState,
    id: &str,
    pid: &str,
    version: i32,
    action_id: &str,
    allowed: Json,
    now: i64,
) -> Json {
    call(
        state,
        "compensation.intervention_open",
        json!({
            "id": id,
            "pid": pid,
            "version": version,
            "actionId": action_id,
            "allowedResolutions": allowed,
            "failure": {"value": {"data": "b3BlcmF0b3I="}}
        }),
        now,
    )
}

#[test]
fn terminal_failed_action_acknowledges_a_custom_allowed_resolution() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let failed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({
            "failure": {"value": {"data": "cmVsZWFzZQ=="}},
            "allowedResolutions": ["retry", "escalated_to_finance", "mark_completed"]
        }),
        NOW + 1,
    );
    assert_eq!(failed["head"]["status"], 200, "{failed}");
    assert_eq!(
        failed["data"]["compensation"]["outcome"],
        "compensation_failed"
    );

    let contradicted = resolve(
        &mut state,
        "booking-1",
        "release",
        "escalated_to_finance",
        Some("completed"),
        NOW + 2,
    );
    assert_eq!(contradicted["head"]["status"], 409, "{contradicted}");
    assert_eq!(contradicted["data"]["code"], "resolution_conflict");

    let acknowledged = resolve(
        &mut state,
        "booking-1",
        "release",
        "escalated_to_finance",
        None,
        NOW + 3,
    );
    assert_eq!(acknowledged["head"]["status"], 200, "{acknowledged}");
    let record = &acknowledged["data"]["compensation"];
    assert_eq!(record["phase"], "compensation_failed");
    assert_eq!(record["outcome"], "compensation_failed");
    assert_eq!(record["intervention"]["status"], "resolved");
    assert_eq!(record["intervention"]["resolution"], "escalated_to_finance");
    assert_eq!(record["actions"][0]["state"], "failed");
    assert_eq!(record["actions"][0]["reports"].as_array().unwrap().len(), 1);
    assert_eq!(record["interventions"].as_array().unwrap().len(), 1);
}

#[test]
fn terminal_failed_failed_action_acknowledges_mark_failed_outside_the_allowed_list() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let failed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({
            "failure": {"value": {"data": "cmVsZWFzZQ=="}},
            "allowedResolutions": ["mark_completed"]
        }),
        NOW + 1,
    );
    assert_eq!(failed["head"]["status"], 200, "{failed}");
    assert_eq!(
        failed["data"]["compensation"]["phase"],
        "compensation_failed"
    );

    let acknowledged = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_failed",
        None,
        NOW + 2,
    );
    assert_eq!(acknowledged["head"]["status"], 200, "{acknowledged}");
    let record = &acknowledged["data"]["compensation"];
    assert_eq!(record["phase"], "compensation_failed");
    assert_eq!(record["intervention"]["status"], "resolved");
    assert_eq!(record["intervention"]["resolution"], "mark_failed");
    assert_eq!(
        record["intervention"]["allowedResolutions"],
        json!(["mark_completed"])
    );
    assert_eq!(record["actions"][0]["state"], "failed");
}

#[test]
fn terminal_failed_failed_action_acknowledges_mark_failed_when_only_retry_is_allowed() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([action("release", "booking-1/reserve")]),
        original_failure(),
    );
    let failed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({
            "failure": {"value": {"data": "cmVsZWFzZQ=="}},
            "allowedResolutions": ["retry"]
        }),
        NOW + 1,
    );
    assert_eq!(failed["head"]["status"], 200, "{failed}");

    let acknowledged = resolve(
        &mut state,
        "booking-1",
        "release",
        "mark_failed",
        None,
        NOW + 2,
    );
    assert_eq!(acknowledged["head"]["status"], 200, "{acknowledged}");
    let record = &acknowledged["data"]["compensation"];
    assert_eq!(record["intervention"]["status"], "resolved");
    assert_eq!(record["intervention"]["resolution"], "mark_failed");
    assert_eq!(
        record["intervention"]["allowedResolutions"],
        json!(["retry"])
    );
    assert_eq!(record["actions"][0]["state"], "failed");
}

#[test]
fn terminal_failed_unsettled_action_acknowledges_a_mark_outside_the_allowed_list() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("refund", "booking-1/charge"),
            action("release", "booking-1/reserve")
        ]),
        original_failure(),
    );
    let unknown = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "refund",
        Some("unknown"),
        json!({"allowedResolutions": ["retry"]}),
        NOW + 1,
    );
    assert_eq!(unknown["head"]["status"], 200, "{unknown}");
    let failed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({"failure": {"value": {"data": "cmVsZWFzZQ=="}}}),
        NOW + 2,
    );
    assert_eq!(failed["head"]["status"], 200, "{failed}");
    assert_eq!(
        failed["data"]["compensation"]["phase"],
        "compensation_failed"
    );
    assert_eq!(
        failed["data"]["compensation"]["intervention"]["actionId"],
        "refund"
    );

    let acknowledged = resolve(
        &mut state,
        "booking-1",
        "refund",
        "mark_completed",
        Some("completed"),
        NOW + 3,
    );
    assert_eq!(acknowledged["head"]["status"], 200, "{acknowledged}");
    let record = &acknowledged["data"]["compensation"];
    assert_eq!(record["intervention"]["status"], "resolved");
    assert_eq!(record["intervention"]["resolution"], "mark_completed");
    assert_eq!(
        record["intervention"]["allowedResolutions"],
        json!(["retry"])
    );
    assert_eq!(record["actions"][0]["state"], "completed");
    assert_eq!(record["actions"][1]["state"], "failed");
}

#[test]
fn terminal_failed_in_progress_intervention_requires_and_records_an_outcome() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("refund", "booking-1/charge"),
            action("release", "booking-1/reserve")
        ]),
        original_failure(),
    );
    let opened = open_operator_step(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "refund",
        json!(["mark_failed", "mark_completed", "confirmed_by_bank"]),
        NOW + 1,
    );
    assert_eq!(opened["head"]["status"], 200, "{opened}");
    let failed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({"failure": {"value": {"data": "cmVsZWFzZQ=="}}}),
        NOW + 2,
    );
    assert_eq!(failed["head"]["status"], 200, "{failed}");
    let record = &failed["data"]["compensation"];
    assert_eq!(record["outcome"], "compensation_failed");
    assert_eq!(record["intervention"]["actionId"], "refund");
    assert_eq!(record["intervention"]["status"], "open");
    assert_eq!(record["actions"][0]["state"], "in_progress");

    let missing = resolve(
        &mut state,
        "booking-1",
        "refund",
        "confirmed_by_bank",
        None,
        NOW + 3,
    );
    assert_eq!(missing["head"]["status"], 409, "{missing}");
    assert_eq!(missing["data"]["code"], "compensation_closed");

    let still_unknown = resolve(
        &mut state,
        "booking-1",
        "refund",
        "confirmed_by_bank",
        Some("unknown"),
        NOW + 4,
    );
    assert_eq!(still_unknown["head"]["status"], 400, "{still_unknown}");
    assert_eq!(still_unknown["data"]["code"], "invalid_resolution");

    let contradicted = resolve(
        &mut state,
        "booking-1",
        "refund",
        "mark_failed",
        Some("completed"),
        NOW + 5,
    );
    assert_eq!(contradicted["head"]["status"], 409, "{contradicted}");
    assert_eq!(contradicted["data"]["code"], "resolution_conflict");
    assert_eq!(
        contradicted["data"]["compensation"]["intervention"]["status"],
        "open"
    );

    let resolved = resolve(
        &mut state,
        "booking-1",
        "refund",
        "confirmed_by_bank",
        Some("completed"),
        NOW + 6,
    );
    assert_eq!(resolved["head"]["status"], 200, "{resolved}");
    let record = &resolved["data"]["compensation"];
    assert_eq!(record["phase"], "compensation_failed");
    assert_eq!(record["outcome"], "compensation_failed");
    assert_eq!(record["intervention"]["status"], "resolved");
    assert_eq!(record["intervention"]["resolution"], "confirmed_by_bank");
    assert_eq!(record["actions"][0]["state"], "completed");
    assert_eq!(record["actions"][0]["outcome"], "completed");
    assert_eq!(record["actions"][0]["reports"].as_array().unwrap().len(), 1);
    assert_eq!(record["actions"][1]["state"], "failed");
    assert_eq!(record["interventions"].as_array().unwrap().len(), 1);
    assert_eq!(resolved["data"]["promise"]["state"], "rejected");

    let replay = resolve(
        &mut state,
        "booking-1",
        "refund",
        "confirmed_by_bank",
        Some("completed"),
        NOW + 7,
    );
    assert_eq!(replay["head"]["status"], 200, "{replay}");
    assert_eq!(
        replay["data"]["compensation"],
        resolved["data"]["compensation"]
    );
    let changed = resolve(
        &mut state,
        "booking-1",
        "refund",
        "confirmed_by_bank",
        Some("failed"),
        NOW + 8,
    );
    assert_eq!(changed["head"]["status"], 409, "{changed}");
    assert_eq!(changed["data"]["code"], "resolution_conflict");
}

#[test]
fn terminal_failed_completed_action_acknowledges_without_reopening_its_outcome() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "booking-1");
    let version = acquire(&mut state, "booking-1", "worker-a", 0);
    begin(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        json!([
            action("refund", "booking-1/charge"),
            action("release", "booking-1/reserve")
        ]),
        original_failure(),
    );
    let opened = open_operator_step(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "refund",
        json!(["mark_failed", "mark_completed"]),
        NOW + 1,
    );
    assert_eq!(opened["head"]["status"], 200, "{opened}");
    let completed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "refund",
        Some("completed"),
        json!({}),
        NOW + 2,
    );
    assert_eq!(completed["head"]["status"], 200, "{completed}");
    let failed = report(
        &mut state,
        "booking-1",
        "worker-a",
        version,
        "release",
        Some("failed"),
        json!({"failure": {"value": {"data": "cmVsZWFzZQ=="}}}),
        NOW + 3,
    );
    assert_eq!(failed["head"]["status"], 200, "{failed}");
    let record = &failed["data"]["compensation"];
    assert_eq!(record["outcome"], "compensation_failed");
    assert_eq!(record["intervention"]["actionId"], "refund");
    assert_eq!(record["intervention"]["status"], "open");
    assert_eq!(record["actions"][0]["state"], "completed");

    let marked_failed = resolve(
        &mut state,
        "booking-1",
        "refund",
        "mark_failed",
        None,
        NOW + 4,
    );
    assert_eq!(marked_failed["head"]["status"], 409, "{marked_failed}");
    assert_eq!(marked_failed["data"]["code"], "resolution_conflict");
    let changed = resolve(
        &mut state,
        "booking-1",
        "refund",
        "mark_completed",
        Some("failed"),
        NOW + 5,
    );
    assert_eq!(changed["head"]["status"], 409, "{changed}");
    assert_eq!(changed["data"]["code"], "resolution_conflict");

    let acknowledged = resolve(
        &mut state,
        "booking-1",
        "refund",
        "mark_completed",
        None,
        NOW + 6,
    );
    assert_eq!(acknowledged["head"]["status"], 200, "{acknowledged}");
    let record = &acknowledged["data"]["compensation"];
    assert_eq!(record["outcome"], "compensation_failed");
    assert_eq!(record["intervention"]["status"], "resolved");
    assert_eq!(record["actions"][0]["state"], "completed");
    assert_eq!(record["actions"][0]["reports"].as_array().unwrap().len(), 1);
    assert_eq!(record["interventions"].as_array().unwrap().len(), 1);
}
