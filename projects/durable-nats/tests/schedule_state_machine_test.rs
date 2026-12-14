//! Schedule state-machine correctness tests.
//!
//! Covers every transition for:
//!   handleScheduleCreate, handleScheduleGet, handleScheduleDelete,
//!   handleScheduleTimeout, evalPromiseID, appendScheduleTimeout.
//!

use durable_nats::cron::nats_cron;
use durable_nats::protocol::{
    RequestHead, ScheduleCreateData, ScheduleDeleteData, ScheduleGetData, ScheduleTimeoutData,
    Tags, Value, VERSION,
};
use durable_nats::schedules::{
    eval_promise_id, handle_schedule_create, handle_schedule_delete, handle_schedule_get,
    handle_schedule_timeout,
};
use durable_nats::store::OriginState;
use serde_json::Value as JsonValue;

// ---- helpers ----

fn fresh_state() -> OriginState {
    OriginState::new("test-origin")
}

fn make_head(corr_id: &str) -> RequestHead {
    RequestHead {
        corr_id: corr_id.to_owned(),
        version: VERSION.to_owned(),
        origin: String::new(),
        debug_time: None,
    }
}

fn parse_response(bytes: &[u8]) -> JsonValue {
    serde_json::from_slice(bytes).unwrap()
}

fn make_schedule_create(id: &str, cron: &str, promise_id: &str) -> ScheduleCreateData {
    ScheduleCreateData {
        id: id.to_owned(),
        cron: cron.to_owned(),
        promise_id: promise_id.to_owned(),
        promise_timeout: Some(60_000),
        promise_param: Value::default(),
        promise_tags: Tags(std::collections::HashMap::new()),
    }
}

// "now" = 0 ms (Unix epoch start) so cron next-run is always > now
const NOW: i64 = 0;

// ---- schedule.create ----

#[test]
fn schedule_create_stores_schedule_and_registers_cron_timeout() {
    // Schedule stored and cron timeout registered.
    let mut state = fresh_state();
    let head = make_head("c1");
    let data = make_schedule_create("sched1", "* * * * *", "p-{{.id}}-{{.timestamp}}");

    let resp = handle_schedule_create(&mut state, &head, &data, NOW);
    let v = parse_response(&resp);

    assert_eq!(v["head"]["status"], 200);
    assert!(
        state.schedules.contains_key("sched1"),
        "schedule must be stored"
    );
    assert_eq!(state.schedules["sched1"].cron, "* * * * *");

    // next_run_at must be computed from the cron, not zero
    assert!(
        state.schedules["sched1"].next_run_at > NOW,
        "nextRunAt must be in the future"
    );

    // A cron schedule (not @at, but cron expr) must be registered in timeouts
    let timeout = state
        .timeouts
        .iter()
        .find(|t| t.op == "publish" && t.subject.contains("schedule"));
    assert!(timeout.is_some(), "schedule timeout must be registered");
    let timeout = timeout.unwrap();
    // scheduleAt must be the nats_cron conversion
    let expected_schedule_at = nats_cron("* * * * *");
    assert_eq!(
        timeout.schedule_at, expected_schedule_at,
        "scheduleAt must use nats_cron conversion"
    );
}

#[test]
fn schedule_create_idempotent_second_create_returns_existing() {
    // If the schedule already exists, return it unchanged (idempotent create).
    let mut state = fresh_state();
    let head = make_head("c");
    let data = make_schedule_create("sched2", "0 * * * *", "p-{{.id}}");
    handle_schedule_create(&mut state, &head, &data, NOW);
    let first_next_run_at = state.schedules["sched2"].next_run_at;

    // Second create with different cron; must return the first schedule unchanged
    let data2 = make_schedule_create("sched2", "30 9 * * 1-5", "different-id");
    let resp = handle_schedule_create(&mut state, &head, &data2, NOW + 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(
        state.schedules["sched2"].cron, "0 * * * *",
        "cron must not change on idempotent create"
    );
    assert_eq!(
        state.schedules["sched2"].next_run_at, first_next_run_at,
        "nextRunAt must not change"
    );
}

#[test]
fn schedule_create_with_invalid_cron_returns_400() {
    // Invalid cron expression → 400.
    let mut state = fresh_state();
    let head = make_head("c");
    let data = make_schedule_create("sched-bad", "not a cron", "p");
    let resp = handle_schedule_create(&mut state, &head, &data, NOW);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 400);
    assert!(
        !state.schedules.contains_key("sched-bad"),
        "invalid schedule must not be stored"
    );
}

// ---- schedule.get ----

#[test]
fn schedule_get_returns_404_for_missing_schedule() {
    let state = fresh_state();
    let head = make_head("c");
    let data = ScheduleGetData {
        id: "missing".to_owned(),
    };
    let resp = handle_schedule_get(&state, &head, &data, NOW);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 404);
}

#[test]
fn schedule_get_returns_200_for_existing_schedule() {
    let mut state = fresh_state();
    let head = make_head("c");
    let create_data = make_schedule_create("sched3", "* * * * *", "p-{{.id}}");
    handle_schedule_create(&mut state, &head, &create_data, NOW);

    let get_data = ScheduleGetData {
        id: "sched3".to_owned(),
    };
    let resp = handle_schedule_get(&state, &head, &get_data, NOW);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(v["data"]["schedule"]["id"], "sched3");
    // Check camelCase field names in response
    assert!(
        v["data"]["schedule"].get("nextRunAt").is_some(),
        "nextRunAt must be present (camelCase)"
    );
    assert!(
        v["data"]["schedule"].get("promiseId").is_some(),
        "promiseId must be present (camelCase)"
    );
}

// ---- schedule.delete ----

#[test]
fn schedule_delete_removes_schedule_and_emits_purge_timeout() {
    let mut state = fresh_state();
    let head = make_head("c");
    let create_data = make_schedule_create("sched4", "* * * * *", "p");
    handle_schedule_create(&mut state, &head, &create_data, NOW);
    state.timeouts.clear(); // clear the create-time timeouts

    let delete_data = ScheduleDeleteData {
        id: "sched4".to_owned(),
    };
    let resp = handle_schedule_delete(&mut state, &head, &delete_data, NOW);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert!(
        !state.schedules.contains_key("sched4"),
        "schedule must be removed"
    );
    assert!(
        state
            .timeouts
            .iter()
            .any(|t| t.op == "purge" && t.subject.contains("schedule")),
        "purge timeout must be emitted on delete"
    );
}

#[test]
fn schedule_delete_returns_404_for_missing() {
    let mut state = fresh_state();
    let head = make_head("c");
    let data = ScheduleDeleteData {
        id: "missing".to_owned(),
    };
    let resp = handle_schedule_delete(&mut state, &head, &data, NOW);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 404);
}

// ---- schedule.timeout ----

fn setup_schedule_for_timeout(state: &mut OriginState, id: &str, cron: &str) -> String {
    let head = make_head("th-head");
    let create_data = make_schedule_create(id, cron, "p-{{.id}}-{{.timestamp}}");
    handle_schedule_create(state, &head, &create_data, NOW);
    state.schedules[id].token.clone()
}

#[test]
fn schedule_timeout_with_stale_token_is_noop() {
    // Token mismatch → noop (stale delivery).
    let mut state = fresh_state();
    let _token = setup_schedule_for_timeout(&mut state, "sched5", "* * * * *");
    let next_run_at = state.schedules["sched5"].next_run_at;
    state.messages.clear();

    // Use a different (stale) token
    let data = ScheduleTimeoutData {
        id: "sched5".to_owned(),
        token: "wrong-token".to_owned(),
    };
    let result = handle_schedule_timeout(&mut state, &make_head("c"), &data, NOW + 70_000);
    assert!(result.is_none());
    assert!(
        state.messages.is_empty(),
        "stale token must produce no outbox messages"
    );
    assert_eq!(
        state.schedules["sched5"].next_run_at, next_run_at,
        "stale token must not advance"
    );
}

#[test]
fn schedule_timeout_redelivery_is_noop() {
    // After a fire catches up past `now`, a redelivered fire finds nothing due.
    let mut state = fresh_state();
    let token = setup_schedule_for_timeout(&mut state, "sched6", "* * * * *");
    state.messages.clear();

    let data = ScheduleTimeoutData {
        id: "sched6".to_owned(),
        token,
    };
    handle_schedule_timeout(&mut state, &make_head("c"), &data, NOW + 70_000);
    let fired = state.messages.len();
    assert_eq!(fired, 1);

    let result = handle_schedule_timeout(&mut state, &make_head("c"), &data, NOW + 70_000);
    assert!(result.is_none());
    assert_eq!(
        state.messages.len(),
        fired,
        "redelivery must produce no new outbox messages"
    );
}

#[test]
fn schedule_timeout_emits_promise_create_outgoing_message_with_confirm_true() {
    // Valid timeout: promise.create outgoing message emitted with confirm=true.
    let mut state = fresh_state();
    let token = setup_schedule_for_timeout(&mut state, "sched7", "* * * * *");
    state.messages.clear();

    let data = ScheduleTimeoutData {
        id: "sched7".to_owned(),
        token,
    };
    let result = handle_schedule_timeout(&mut state, &make_head("c"), &data, NOW + 70_000);
    assert!(result.is_none());
    assert!(
        !state.messages.is_empty(),
        "must emit outbox message on valid timeout"
    );
    let msg = &state.messages[0];
    assert!(
        msg.confirm,
        "schedule-fired promise.create must have confirm=true"
    );
    assert!(
        msg.key.starts_with("schedule.timeout:sched7:"),
        "key must be schedule.timeout:<id>:<firedAt>"
    );
}

#[test]
fn schedule_timeout_injects_required_workflow_tags() {
    // Required workflow tags: workflow:origin, workflow:branch, workflow:parent,
    // workflow:prefix (all set to the promise ID) and workflow:schedule (set to the schedule ID).
    let mut state = fresh_state();
    let token = setup_schedule_for_timeout(&mut state, "sched8", "* * * * *");
    state.messages.clear();

    let data = ScheduleTimeoutData {
        id: "sched8".to_owned(),
        token,
    };
    handle_schedule_timeout(&mut state, &make_head("c"), &data, NOW + 70_000);

    assert!(!state.messages.is_empty());
    let msg = &state.messages[0];
    // Parse the inner promise.create request embedded in message
    let raw_msg: serde_json::Value = serde_json::from_str(msg.message.get()).unwrap();
    let tags = &raw_msg["data"]["tags"];
    assert!(
        tags.get("workflow:origin").is_some(),
        "workflow:origin tag must be set"
    );
    assert!(
        tags.get("workflow:branch").is_some(),
        "workflow:branch tag must be set"
    );
    assert!(
        tags.get("workflow:parent").is_some(),
        "workflow:parent tag must be set"
    );
    assert!(
        tags.get("workflow:prefix").is_some(),
        "workflow:prefix tag must be set"
    );
    assert_eq!(
        tags["workflow:schedule"], "sched8",
        "workflow:schedule must be the schedule ID"
    );
}

#[test]
fn schedule_timeout_updates_last_run_at_and_next_run_at() {
    let mut state = fresh_state();
    let token = setup_schedule_for_timeout(&mut state, "sched9", "* * * * *");
    let next_run_at = state.schedules["sched9"].next_run_at;

    let data = ScheduleTimeoutData {
        id: "sched9".to_owned(),
        token,
    };
    handle_schedule_timeout(&mut state, &make_head("c"), &data, NOW + 70_000);

    assert_eq!(state.schedules["sched9"].last_run_at, Some(next_run_at));
    assert_eq!(state.schedules["sched9"].next_run_at, next_run_at + 60_000);
}

#[test]
fn schedule_timeout_catches_up_every_missed_occurrence() {
    // Spec catchUp: every occurrence whose time has passed fires, backdated
    // to its cron instant, until the schedule points at the future.
    let mut state = fresh_state();
    let token = setup_schedule_for_timeout(&mut state, "sched-cu", "* * * * *");
    state.messages.clear();

    let data = ScheduleTimeoutData {
        id: "sched-cu".to_owned(),
        token,
    };
    // First occurrence is at 60_000; now = 250_000 covers 60k/120k/180k/240k.
    handle_schedule_timeout(&mut state, &make_head("c"), &data, NOW + 250_000);

    let fired: Vec<i64> = state
        .messages
        .iter()
        .filter_map(|m| {
            m.key
                .strip_prefix("schedule.timeout:sched-cu:")?
                .parse()
                .ok()
        })
        .collect();
    assert_eq!(fired, vec![60_000, 120_000, 180_000, 240_000]);
    assert_eq!(state.schedules["sched-cu"].last_run_at, Some(240_000));
    assert_eq!(state.schedules["sched-cu"].next_run_at, 300_000);

    for msg in &state.messages {
        let body: JsonValue = serde_json::from_str(msg.message.get()).unwrap();
        let fired_at: i64 = msg.key.rsplit(':').next().unwrap().parse().unwrap();
        assert_eq!(
            body["head"]["workflow:debug_time"], fired_at,
            "occurrence must be backdated to its cron instant"
        );
        assert_eq!(
            body["data"]["timeoutAt"],
            fired_at + 60_000,
            "promiseTimeout window must anchor at the cron instant"
        );
        assert!(
            body["data"]["id"]
                .as_str()
                .unwrap()
                .contains(&fired_at.to_string()),
            "{{{{.timestamp}}}} must expand to the cron instant"
        );
    }
}

#[test]
fn schedule_timeout_missing_schedule_is_noop() {
    let mut state = fresh_state();
    let data = ScheduleTimeoutData {
        id: "does-not-exist".to_owned(),
        token: "t".to_owned(),
    };
    let result = handle_schedule_timeout(&mut state, &make_head("c"), &data, 1_000);
    assert!(result.is_none());
}

// ---- eval_promise_id ----

#[test]
fn eval_promise_id_substitutes_id_and_timestamp() {
    assert_eq!(
        eval_promise_id("{{.id}}-{{.timestamp}}", "my-schedule", 1_700_000_000_000),
        "my-schedule-1700000000000"
    );
}

#[test]
fn eval_promise_id_handles_static_id() {
    assert_eq!(
        eval_promise_id("static-promise-id", "ignored", 0),
        "static-promise-id"
    );
}

#[test]
fn eval_promise_id_passes_through_unknown_placeholders() {
    assert_eq!(eval_promise_id("{{.unknown}}", "s", 1), "{{.unknown}}");
}

#[test]
fn eval_promise_id_substitutes_only_id() {
    assert_eq!(
        eval_promise_id("prefix-{{.id}}", "my-sched", 42),
        "prefix-my-sched"
    );
}

#[test]
fn eval_promise_id_substitutes_only_timestamp() {
    assert_eq!(eval_promise_id("ts-{{.timestamp}}", "s", 9999), "ts-9999");
}

#[test]
fn cron_creation_records_fire_time_without_rewinding_expiry() {
    use durable_nats::handler::dispatch;
    use durable_nats::protocol::{PromiseCreateData, RawRequest, TAG_TARGET};
    let mut state = fresh_state();
    let mut schedule = make_schedule_create("job", "* * * * *", "job-{{.timestamp}}");
    schedule
        .promise_tags
        .0
        .insert(TAG_TARGET.into(), "nats://worker".into());
    handle_schedule_create(&mut state, &make_head("create"), &schedule, 0);
    let wake = ScheduleTimeoutData {
        id: "job".into(),
        token: state.schedules["job"].token.clone(),
    };
    handle_schedule_timeout(&mut state, &make_head("wake"), &wake, 130_000);
    let occurrences = std::mem::take(&mut state.messages);
    assert_eq!(occurrences.len(), 2);
    for (id, deadline) in [("due", 125_000), ("live", 131_000)] {
        let data = PromiseCreateData {
            id: id.into(),
            timeout_at: Some(deadline),
            param: Value::default(),
            tags: Tags(Default::default()),
        };
        durable_nats::promises::apply_promise_create(&mut state, &data, 0, 0);
    }
    for msg in occurrences {
        let req: RawRequest = serde_json::from_str(msg.message.get()).unwrap();
        let bytes = dispatch(&mut state, &req, None, None, 130_000, false).unwrap();
        assert_eq!(parse_response(&bytes)["head"]["status"], 200);
    }
    let expired = &state.promises["job-60000"];
    assert_eq!(expired.created_at, 60_000);
    assert_eq!(expired.timeout_at, 120_000);
    assert_eq!(expired.settled_at, Some(120_000));
    assert_eq!(expired.state, "rejected_timedout");
    assert_eq!(state.tasks["job-60000"].state, "fulfilled");
    assert!(state.messages.iter().all(|m| m.key != "execute:job-60000"));
    let live = &state.promises["job-120000"];
    assert_eq!(live.created_at, 120_000);
    assert_eq!(live.timeout_at, 180_000);
    assert!(live.is_pending());
    assert_eq!(state.promises["due"].state, "rejected_timedout");
    assert!(state.promises["live"].is_pending());
}
