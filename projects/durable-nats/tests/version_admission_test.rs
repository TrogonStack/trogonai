//! Offline contract tests for function-version admission, routing, parking,
//! announce wake, and the fixed backstop.

use std::collections::HashMap;

use durable_nats::protocol::{PromiseCreateData, RawRequest, RequestHead, Tags, Value, VERSION};
use durable_nats::store::OriginState;
use durable_nats::versions::{ChangeId, Cutoff, MarkerScope};
use serde_json::{json, Value as Json};

const NOW: i64 = 1_700_000_000_000;
const ORIGIN: &str = "version-admission";
const TARGET: &str = "nats://workers.main";

fn call(state: &mut OriginState, kind: &str, data: Json) -> Json {
    let req = RawRequest {
        kind: kind.to_owned(),
        head: RequestHead {
            corr_id: "version-test".to_owned(),
            version: VERSION.to_owned(),
            origin: ORIGIN.to_owned(),
            debug_time: None,
        },
        data: serde_json::value::RawValue::from_string(data.to_string()).unwrap(),
    };
    serde_json::from_slice(
        &durable_nats::handler::dispatch(state, &req, None, None, NOW, false).unwrap(),
    )
    .unwrap()
}

fn tags(entries: &[(&str, &str)]) -> Tags {
    Tags(
        entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect::<HashMap<_, _>>(),
    )
}

fn create_versioned(state: &mut OriginState, id: &str, function: &str, version: &str) -> Json {
    call(
        state,
        "promise.create",
        json!({
            "id": id,
            "timeoutAt": NOW + 60_000,
            "param": {},
            "tags": {
                "workflow:target": TARGET,
                "workflow:fn": function,
                "workflow:fn-version": version,
            }
        }),
    )
}

fn create_legacy(state: &mut OriginState, id: &str, function: &str) -> Json {
    call(
        state,
        "promise.create",
        json!({
            "id": id,
            "timeoutAt": NOW + 60_000,
            "param": {},
            "tags": {
                "workflow:target": TARGET,
                "workflow:fn": function,
            }
        }),
    )
}

fn create_direct(state: &mut OriginState, id: &str, function: &str, version: &str) {
    let data = PromiseCreateData {
        id: id.to_owned(),
        timeout_at: Some(NOW + 60_000),
        param: Value::default(),
        tags: tags(&[
            ("workflow:target", TARGET),
            ("workflow:fn", function),
            ("workflow:fn-version", version),
        ]),
    };
    durable_nats::promises::apply_promise_create(state, &data, NOW, NOW);
    durable_nats::tasks::upsert_execute_msg_at(state, id, NOW);
}

fn acquire(state: &mut OriginState, id: &str, version: i32, declaration: Json) -> Json {
    call(
        state,
        "task.acquire",
        json!({
            "id": id,
            "version": version,
            "pid": "worker-test",
            "ttl": 5_000,
            "declaration": declaration,
        }),
    )
}

fn task_create(
    state: &mut OriginState,
    id: &str,
    function: Option<&str>,
    version: Option<&str>,
) -> Json {
    let mut action_tags = json!({"workflow:target": TARGET});
    if let Some(function) = function {
        action_tags["workflow:fn"] = json!(function);
    }
    if let Some(version) = version {
        action_tags["workflow:fn-version"] = json!(version);
    }
    call(
        state,
        "task.create",
        json!({
            "pid": "worker-test",
            "ttl": 5_000,
            "action": {
                "kind": "promise.create",
                "head": {"corrId": "task-create", "version": VERSION},
                "data": {
                    "id": id,
                    "timeoutAt": NOW + 60_000,
                    "param": {},
                    "tags": action_tags,
                }
            }
        }),
    )
}

fn execute_addresses(state: &OriginState, id: &str) -> Vec<String> {
    state
        .messages
        .iter()
        .filter(|message| message.key == format!("execute:{id}"))
        .map(|message| message.address.clone())
        .collect()
}

#[test]
fn function_version_tag_is_validated_at_promise_creation() {
    let mut state = OriginState::new(ORIGIN);
    for version in ["", "has.dot", "has space", "white\nspace", &"x".repeat(65)] {
        let response = call(
            &mut state,
            "promise.create",
            json!({
                "id": format!("bad-{}", version.len()),
                "timeoutAt": NOW + 60_000,
                "tags": {"workflow:fn-version": version}
            }),
        );
        assert_eq!(response["head"]["status"], 400, "{version:?}: {response}");
        assert_eq!(
            response["data"]["code"], "invalid_function_version",
            "{version:?}: {response}"
        );
    }
    assert!(state.promises.is_empty());

    let response = call(
        &mut state,
        "promise.create",
        json!({
            "id": "good",
            "timeoutAt": NOW + 60_000,
            "tags": {"workflow:fn-version": "v2_1-A"}
        }),
    );
    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(state.promises["good"].tags["workflow:fn-version"], "v2_1-A");
}

#[test]
fn nested_create_paths_reject_an_invalid_function_version() {
    let mut state = OriginState::new(ORIGIN);
    let task_create = call(
        &mut state,
        "task.create",
        json!({
            "pid": "worker",
            "ttl": 5_000,
            "action": {
                "kind": "promise.create",
                "head": {"corrId": "nested", "version": VERSION},
                "data": {
                    "id": "nested-task",
                    "timeoutAt": NOW + 60_000,
                    "tags": {"workflow:target": TARGET, "workflow:fn-version": "bad.version"}
                }
            }
        }),
    );
    assert_eq!(task_create["head"]["status"], 400, "{task_create}");
    assert_eq!(
        task_create["data"]["code"], "invalid_function_version",
        "{task_create}"
    );

    let schedule = call(
        &mut state,
        "schedule.create",
        json!({
            "id": "bad-schedule",
            "cron": "* * * * *",
            "promiseId": "scheduled",
            "promiseTimeout": 60_000,
            "promiseTags": {"workflow:fn-version": "bad.version"}
        }),
    );
    assert_eq!(schedule["head"]["status"], 400, "{schedule}");
    assert_eq!(
        schedule["data"]["code"], "invalid_function_version",
        "{schedule}"
    );
    assert!(state.promises.is_empty());
    assert!(state.schedules.is_empty());
}

#[test]
fn function_version_tag_is_not_counted_as_a_change_marker() {
    let change = ChangeId::parse("ship-v2").unwrap();
    let run = durable_nats::protocol::Promise {
        id: "run".to_owned(),
        state: "pending".to_owned(),
        param: Value::default(),
        value: Value::default(),
        tags: HashMap::from([
            ("workflow:target".to_owned(), TARGET.to_owned()),
            ("workflow:fn".to_owned(), "work".to_owned()),
            ("workflow:fn-version".to_owned(), "ship-v2".to_owned()),
        ]),
        timeout_at: NOW + 60_000,
        created_at: NOW,
        settled_at: None,
        settlement_seq: None,
    };
    let marker_shaped = durable_nats::protocol::Promise {
        id: "run/version/ship-v2".to_owned(),
        state: "pending".to_owned(),
        param: Value::default(),
        value: Value::default(),
        tags: HashMap::from([("workflow:fn-version".to_owned(), "ship-v2".to_owned())]),
        timeout_at: NOW + 60_000,
        created_at: NOW,
        settled_at: None,
        settlement_seq: None,
    };
    let report = durable_nats::versions::evaluate(
        &change,
        std::slice::from_ref(&run),
        std::slice::from_ref(&marker_shaped),
        None,
        MarkerScope::AnyRun,
    );
    assert!(report.pending_runs_with_marker.is_empty(), "{report:?}");
    assert!(matches!(report.cutoff, Cutoff::Unknown), "{report:?}");
    assert!(report
        .blockers
        .iter()
        .all(|blocker| !format!("{:?}", blocker.reason).contains("marker")));
}

#[test]
fn acquire_fence_refuses_a_missing_or_wrong_declaration_without_mutating() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_versioned(&mut state, "run", "work", "v2")["head"]["status"],
        200
    );
    assert!(state.tasks["run"].parked.is_some());
    let before = serde_json::to_value(&state.tasks["run"]).unwrap();

    let missing = acquire(&mut state, "run", 0, json!([]));
    assert_eq!(missing["head"]["status"], 409, "{missing}");
    assert_eq!(missing["data"]["reason"], "version_mismatch", "{missing}");
    assert_eq!(
        serde_json::to_value(&state.tasks["run"]).unwrap(),
        before,
        "refusal must not change the task"
    );

    let wrong = acquire(
        &mut state,
        "run",
        0,
        json!([{"function": "work", "version": "v1"}]),
    );
    assert_eq!(wrong["head"]["status"], 409, "{wrong}");
    assert_eq!(wrong["data"]["reason"], "version_mismatch", "{wrong}");
    assert_eq!(wrong["data"]["code"], "version_mismatch", "{wrong}");
    assert_eq!(
        serde_json::to_value(&state.tasks["run"]).unwrap(),
        before,
        "refusal must not change the task"
    );

    let accepted = acquire(
        &mut state,
        "run",
        0,
        json!([{"function": "work", "version": "v2"}]),
    );
    assert_eq!(accepted["head"]["status"], 200, "{accepted}");
    assert_eq!(accepted["data"]["task"]["state"], "acquired");
    assert_eq!(accepted["data"]["task"]["version"], 1);
    assert_eq!(accepted["data"]["task"]["attempt"], 1);
    assert!(accepted["data"]["task"].get("parked").is_none());
    assert!(
        state.tasks["run"].parked.is_none(),
        "a claim ends the parking episode"
    );
}

#[test]
fn task_create_reacquire_fence_refuses_mismatched_action_tags_without_mutating() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_versioned(&mut state, "run", "work", "v2")["head"]["status"],
        200
    );
    assert!(state.tasks["run"].parked.is_some());
    let before = serde_json::to_value(&state.tasks["run"]).unwrap();

    let missing_version = task_create(&mut state, "run", Some("work"), None);
    assert_eq!(missing_version["head"]["status"], 409, "{missing_version}");
    assert_eq!(missing_version["data"]["code"], "version_mismatch");
    assert_eq!(missing_version["data"]["reason"], "version_mismatch");
    assert_eq!(missing_version["data"]["function"], "work");
    assert_eq!(missing_version["data"]["version"], "v2");
    assert_eq!(
        serde_json::to_value(&state.tasks["run"]).unwrap(),
        before,
        "a missing action version must not change the task"
    );

    let wrong_version = task_create(&mut state, "run", Some("work"), Some("v1"));
    assert_eq!(wrong_version["head"]["status"], 409, "{wrong_version}");
    assert_eq!(wrong_version["data"]["reason"], "version_mismatch");
    assert_eq!(
        serde_json::to_value(&state.tasks["run"]).unwrap(),
        before,
        "a wrong action version must not change the task"
    );

    let wrong_function = task_create(&mut state, "run", Some("other"), Some("v2"));
    assert_eq!(wrong_function["head"]["status"], 409, "{wrong_function}");
    assert_eq!(wrong_function["data"]["reason"], "version_mismatch");
    assert_eq!(
        serde_json::to_value(&state.tasks["run"]).unwrap(),
        before,
        "a wrong action function must not change the task"
    );
    assert!(state.tasks["run"].parked.is_some());
}

#[test]
fn task_create_reacquire_with_matching_action_tags_clears_parking() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_versioned(&mut state, "run", "work", "v2")["head"]["status"],
        200
    );
    assert!(state.tasks["run"].parked.is_some());

    let response = task_create(&mut state, "run", Some("work"), Some("v2"));

    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(response["data"]["task"]["state"], "acquired");
    assert_eq!(response["data"]["task"]["version"], 1);
    assert_eq!(response["data"]["task"]["attempt"], 1);
    assert!(state.tasks["run"].parked.is_none());
}

#[test]
fn task_create_reacquire_of_a_legacy_task_ignores_action_version_tags() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_legacy(&mut state, "legacy", "work")["head"]["status"],
        200
    );

    let response = task_create(&mut state, "legacy", Some("work"), Some("v9"));

    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(response["data"]["task"]["state"], "acquired");
    assert_eq!(response["data"]["task"]["version"], 1);
}

#[test]
fn task_create_reacquire_keeps_not_due_retry_conflict_before_the_fence() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_versioned(&mut state, "run", "work", "v2")["head"]["status"],
        200
    );
    state.tasks.get_mut("run").unwrap().next_retry_at = Some(NOW + 10_000);
    let before = serde_json::to_value(&state.tasks["run"]).unwrap();

    let response = task_create(&mut state, "run", Some("work"), Some("v1"));

    assert_eq!(response["head"]["status"], 409, "{response}");
    assert_eq!(response["data"], json!("conflict"), "{response}");
    assert_eq!(
        serde_json::to_value(&state.tasks["run"]).unwrap(),
        before,
        "the retry conflict must not change the task"
    );
}

#[test]
fn legacy_task_ignores_the_worker_declaration() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_legacy(&mut state, "legacy", "work")["head"]["status"],
        200
    );
    let response = acquire(
        &mut state,
        "legacy",
        0,
        json!([{"function": "other", "version": "v9"}]),
    );
    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(response["data"]["task"]["state"], "acquired");
}

#[test]
fn versioned_task_routes_to_the_versioned_subject_and_parks() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_versioned(&mut state, "run", "work", "v2")["head"]["status"],
        200
    );
    assert_eq!(
        execute_addresses(&state, "run"),
        vec!["nats://workers.main.v2"]
    );
    let task = &state.tasks["run"];
    assert_eq!(task.version, 0);
    assert_eq!(task.state, "pending");
    let parked = task.parked.as_ref().unwrap();
    assert_eq!(parked.reason.as_str(), "version_unavailable");
    assert_eq!(parked.function, "work");
    assert_eq!(parked.version, "v2");
    assert_eq!(parked.subject, "nats://workers.main.v2");
    assert_eq!(parked.dispatch_count, 1);
    assert_eq!(parked.last_dispatch_at, NOW);
    assert_eq!(
        task.timeout_at,
        Some(NOW + durable_nats::constants::VERSIONED_TASK_REOFFER_MS)
    );

    let inspection = call(&mut state, "run.inspect", json!({"id": "run"}));
    assert_eq!(inspection["head"]["status"], 200, "{inspection}");
    assert_eq!(
        inspection["data"]["reason"]["kind"], "version_unavailable",
        "{inspection}"
    );
    assert_eq!(inspection["data"]["reason"]["function"], "work");
    assert_eq!(inspection["data"]["reason"]["version"], "v2");
    assert_eq!(
        inspection["data"]["reason"]["subject"],
        "nats://workers.main.v2"
    );
    assert_eq!(inspection["data"]["reason"]["dispatchCount"], 1);
    assert_eq!(inspection["data"]["reason"]["lastDispatchAt"], NOW);
    assert_eq!(inspection["data"]["observations"]["parked"][0]["id"], "run");
    assert_eq!(
        state.promises["run"].tags["workflow:target"], TARGET,
        "the target tag must not be rewritten"
    );
}

#[test]
fn versioned_tag_without_a_function_does_not_derive_a_worker_subject() {
    let mut state = OriginState::new(ORIGIN);
    let response = call(
        &mut state,
        "promise.create",
        json!({
            "id": "run",
            "timeoutAt": NOW + 60_000,
            "tags": {"workflow:target": TARGET, "workflow:fn-version": "v2"}
        }),
    );
    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(execute_addresses(&state, "run"), vec![TARGET]);
    assert_eq!(state.tasks["run"].parked.as_ref().unwrap().subject, TARGET);
    let refused = acquire(
        &mut state,
        "run",
        0,
        json!([{"function": "work", "version": "v2"}]),
    );
    assert_eq!(refused["head"]["status"], 409, "{refused}");
    assert_eq!(refused["data"]["reason"], "version_mismatch");
}

#[test]
fn version_matching_is_exact_and_case_sensitive() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_versioned(&mut state, "run", "work", "v2")["head"]["status"],
        200
    );
    let refused = acquire(
        &mut state,
        "run",
        0,
        json!([{"function": "work", "version": "V2"}]),
    );
    assert_eq!(refused["head"]["status"], 409, "{refused}");
    assert_eq!(refused["data"]["reason"], "version_mismatch");
}

#[test]
fn untagged_task_keeps_its_subject_and_has_no_parking() {
    let mut state = OriginState::new(ORIGIN);
    state.retry_ttl = 1;
    assert_eq!(
        create_legacy(&mut state, "legacy", "work")["head"]["status"],
        200
    );
    assert_eq!(execute_addresses(&state, "legacy"), vec![TARGET]);
    assert!(state.tasks["legacy"].parked.is_none());
    assert_eq!(state.tasks["legacy"].timeout_at, Some(NOW + 1));
}

#[test]
fn resume_recomputes_the_same_versioned_subject() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_versioned(&mut state, "run", "work", "v1")["head"]["status"],
        200
    );
    let acquired = acquire(
        &mut state,
        "run",
        0,
        json!([{"function": "work", "version": "v1"}]),
    );
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;

    let approval = call(
        &mut state,
        "promise.create",
        json!({
            "id": "approval",
            "timeoutAt": NOW + 60_000,
            "tags": {"workflow:external": "true"}
        }),
    );
    assert_eq!(approval["head"]["status"], 200, "{approval}");
    let suspended = call(
        &mut state,
        "task.suspend",
        json!({
            "id": "run",
            "version": version,
            "actions": [{
                "kind": "promise.register_callback",
                "head": {"corrId": "suspend", "version": VERSION},
                "data": {"awaiter": "run", "awaited": "approval"}
            }]
        }),
    );
    assert_eq!(suspended["head"]["status"], 200, "{suspended}");

    let settled = call(
        &mut state,
        "promise.settle",
        json!({"id": "approval", "state": "resolved", "value": {}}),
    );
    assert_eq!(settled["head"]["status"], 200, "{settled}");
    assert_eq!(
        execute_addresses(&state, "run"),
        vec!["nats://workers.main.v1"]
    );
    let parked = state.tasks["run"].parked.as_ref().unwrap();
    assert_eq!(parked.subject, "nats://workers.main.v1");
}

#[test]
fn announce_wakes_matching_parked_tasks_and_keeps_the_versioned_subject() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_versioned(&mut state, "run", "work", "v2")["head"]["status"],
        200
    );
    let wrong_group = call(
        &mut state,
        "worker.announce",
        json!({"group": "other", "declaration": [{"function": "work", "version": "v2"}]}),
    );
    assert_eq!(wrong_group["data"]["reoffered"], 0, "{wrong_group}");

    let wrong_version = call(
        &mut state,
        "worker.announce",
        json!({"group": "main", "declaration": [{"function": "work", "version": "v1"}]}),
    );
    assert_eq!(wrong_version["data"]["reoffered"], 0, "{wrong_version}");

    let wrong_function = call(
        &mut state,
        "worker.announce",
        json!({"group": "main", "declaration": [{"function": "other", "version": "v2"}]}),
    );
    assert_eq!(wrong_function["data"]["reoffered"], 0, "{wrong_function}");

    let announced = call(
        &mut state,
        "worker.announce",
        json!({"group": "main", "declaration": [{"function": "work", "version": "v2"}]}),
    );
    assert_eq!(announced["head"]["status"], 200, "{announced}");
    assert_eq!(announced["data"]["reoffered"], 1, "{announced}");
    assert_eq!(announced["data"]["truncated"], false, "{announced}");
    assert_eq!(
        execute_addresses(&state, "run"),
        vec!["nats://workers.main.v2"]
    );
    assert_eq!(
        state.tasks["run"].parked.as_ref().unwrap().dispatch_count,
        2
    );
    assert_eq!(state.tasks["run"].version, 0);
}

#[test]
fn announce_matches_the_encoded_group_without_aliasing_literal_escapes() {
    let mut state = OriginState::new(ORIGIN);
    let created = call(
        &mut state,
        "promise.create",
        json!({
            "id": "run",
            "timeoutAt": NOW + 60_000,
            "param": {},
            "tags": {
                "workflow:target": "nats://workers.ops%2Feast",
                "workflow:fn": "work",
                "workflow:fn-version": "v2",
            }
        }),
    );
    assert_eq!(created["head"]["status"], 200, "{created}");

    for (group, expected) in [("ops%2Feast", 0), ("ops/east", 1)] {
        let reply = call(
            &mut state,
            "worker.announce",
            json!({"group": group, "declaration": [{"function": "work", "version": "v2"}]}),
        );
        assert_eq!(reply["head"]["status"], 200, "{reply}");
        assert_eq!(reply["data"]["reoffered"], expected, "{group}: {reply}");
    }
    assert_eq!(
        execute_addresses(&state, "run"),
        vec!["nats://workers.ops%2Feast.v2"]
    );
}

#[test]
fn announce_does_not_store_a_roster() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_versioned(&mut state, "run", "work", "v2")["head"]["status"],
        200
    );
    let keys = |state: &OriginState| {
        serde_json::to_value(state)
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = keys(&state);
    let announced = call(
        &mut state,
        "worker.announce",
        json!({"group": "main", "declaration": [{"function": "work", "version": "v2"}]}),
    );
    assert_eq!(announced["head"]["status"], 200, "{announced}");
    assert_eq!(keys(&state), before);
}

#[test]
fn announce_reoffer_is_bounded_and_rotates() {
    let mut state = OriginState::new(ORIGIN);
    let total = durable_nats::constants::MAX_PARKED_WAKE_PER_ANNOUNCE + 4;
    for index in 0..total {
        create_direct(&mut state, &format!("run-{index:03}"), "work", "v2");
    }
    let first = call(
        &mut state,
        "worker.announce",
        json!({"group": "main", "declaration": [{"function": "work", "version": "v2"}]}),
    );
    assert_eq!(
        first["data"]["reoffered"],
        durable_nats::constants::MAX_PARKED_WAKE_PER_ANNOUNCE as u64,
        "{first}"
    );
    assert_eq!(first["data"]["truncated"], true, "{first}");

    let second = call(
        &mut state,
        "worker.announce",
        json!({"group": "main", "declaration": [{"function": "work", "version": "v2"}]}),
    );
    assert_eq!(second["data"]["reoffered"], 4, "{second}");
    assert_eq!(second["data"]["truncated"], false, "{second}");
}

#[test]
fn announce_reoffers_a_task_parked_at_an_earlier_dispatch() {
    let mut state = OriginState::new(ORIGIN);
    create_direct(&mut state, "run", "work", "v2");
    let task = state.tasks.get_mut("run").unwrap();
    task.parked.as_mut().unwrap().last_dispatch_at = NOW - 1;
    task.parked.as_mut().unwrap().dispatch_count = 2;
    let announced = call(
        &mut state,
        "worker.announce",
        json!({"group": "main", "declaration": [{"function": "work", "version": "v2"}]}),
    );
    assert_eq!(announced["data"]["reoffered"], 1, "{announced}");
    assert_eq!(
        state.tasks["run"].parked.as_ref().unwrap().dispatch_count,
        3
    );
}

#[test]
fn dispatch_count_saturates() {
    let mut state = OriginState::new(ORIGIN);
    create_direct(&mut state, "run", "work", "v2");
    let task = state.tasks.get_mut("run").unwrap();
    task.parked.as_mut().unwrap().last_dispatch_at = NOW - 1;
    task.parked.as_mut().unwrap().dispatch_count = u64::MAX;
    let announced = call(
        &mut state,
        "worker.announce",
        json!({"group": "main", "declaration": [{"function": "work", "version": "v2"}]}),
    );
    assert_eq!(announced["data"]["reoffered"], 1, "{announced}");
    assert_eq!(
        state.tasks["run"].parked.as_ref().unwrap().dispatch_count,
        u64::MAX
    );
}

#[test]
fn a_future_application_retry_wins_over_the_backstop() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_versioned(&mut state, "run", "work", "v2")["head"]["status"],
        200
    );
    let acquired = acquire(
        &mut state,
        "run",
        0,
        json!([{"function": "work", "version": "v2"}]),
    );
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    let released = call(
        &mut state,
        "task.release",
        json!({
            "id": "run",
            "version": version,
            "retry": {"policyId": "p", "failureClass": "business", "retryAfter": 10_000}
        }),
    );
    assert_eq!(released["head"]["status"], 200, "{released}");
    let task = &state.tasks["run"];
    assert_eq!(task.state, "pending");
    assert!(task.parked.is_none());
    assert_eq!(task.timeout_at, Some(NOW + 10_000));

    let timeout = durable_nats::protocol::TaskTimeoutData {
        id: "run".to_owned(),
        version: task.version,
        timeout_type: durable_nats::protocol::TASK_TIMEOUT_TYPE_RETRY,
        timeout_at: NOW + 10_000,
    };
    let head = RequestHead {
        corr_id: "timeout".to_owned(),
        version: VERSION.to_owned(),
        origin: ORIGIN.to_owned(),
        debug_time: None,
    };
    durable_nats::tasks::handle_task_timeout(&mut state, &head, &timeout, NOW + 10_000);
    let task = &state.tasks["run"];
    assert_eq!(
        task.timeout_at,
        Some(NOW + 10_000 + durable_nats::constants::VERSIONED_TASK_REOFFER_MS)
    );
    assert_eq!(
        task.parked.as_ref().unwrap().subject,
        "nats://workers.main.v2"
    );
}

#[test]
fn a_future_retry_clears_parking_without_dispatching() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_versioned(&mut state, "run", "work", "v2")["head"]["status"],
        200
    );
    state.tasks.get_mut("run").unwrap().next_retry_at = Some(NOW + 10_000);
    durable_nats::tasks::schedule_pending_offer(&mut state, "run", NOW);
    let task = &state.tasks["run"];
    assert!(task.parked.is_none());
    assert_eq!(task.timeout_at, Some(NOW + 10_000));
}

#[test]
fn an_invalid_version_in_raw_state_is_not_appended_to_a_subject() {
    let mut state = OriginState::new(ORIGIN);
    let data = PromiseCreateData {
        id: "run".to_owned(),
        timeout_at: Some(NOW + 60_000),
        param: Value::default(),
        tags: tags(&[
            ("workflow:target", TARGET),
            ("workflow:fn", "work"),
            ("workflow:fn-version", "bad.version"),
        ]),
    };
    durable_nats::promises::apply_promise_create(&mut state, &data, NOW, NOW);
    durable_nats::tasks::upsert_execute_msg_at(&mut state, "run", NOW);
    assert_eq!(execute_addresses(&state, "run"), vec![TARGET]);
}

#[test]
fn inspect_parks_are_bounded() {
    let mut state = OriginState::new(ORIGIN);
    create_direct(&mut state, "root", "work", "v2");
    for index in 0..(durable_nats::constants::MAX_PARKED_OBSERVATIONS + 20) {
        create_direct(&mut state, &format!("root/{index}"), "child", "v1");
    }
    let inspection = call(&mut state, "run.inspect", json!({"id": "root"}));
    assert_eq!(inspection["head"]["status"], 200, "{inspection}");
    let parked = inspection["data"]["observations"]["parked"]
        .as_array()
        .unwrap();
    assert_eq!(
        parked.len(),
        durable_nats::constants::MAX_PARKED_OBSERVATIONS
    );
    assert_eq!(inspection["data"]["truncated"], true);
}

#[test]
fn declaration_lists_are_bounded() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_versioned(&mut state, "run", "work", "v2")["head"]["status"],
        200
    );
    let too_many: Vec<Json> = (0..=durable_nats::constants::MAX_WORKER_DECLARATION_PAIRS)
        .map(|index| json!({"function": format!("fn-{index}"), "version": "v2"}))
        .collect();
    let response = acquire(&mut state, "run", 0, Json::Array(too_many.clone()));
    assert_eq!(response["head"]["status"], 400, "{response}");
    assert_eq!(response["data"]["code"], "invalid_worker_declaration");

    let announced = call(
        &mut state,
        "worker.announce",
        json!({"group": "main", "declaration": too_many}),
    );
    assert_eq!(announced["head"]["status"], 400, "{announced}");
    assert_eq!(announced["data"]["code"], "invalid_worker_declaration");
}

#[test]
fn pre_change_task_record_decodes_without_parking() {
    let stored: durable_nats::store::StoredTask = serde_json::from_value(json!({
        "id": "old-task",
        "state": "acquired",
        "version": 3,
        "resumes": ["child"],
        "ttl": 5000,
        "pid": "worker-old",
        "timeoutAt": 9000
    }))
    .unwrap();
    assert!(stored.parked.is_none());
    let wire = serde_json::to_value(stored.to_task()).unwrap();
    assert!(wire.get("parked").is_none(), "{wire}");
}

#[test]
fn engine_advertises_version_admission_and_routing() {
    let info = durable_nats::engine::EngineInfo::current();
    assert!(info
        .capabilities
        .contains(&durable_nats::engine::TASK_VERSION_ADMISSION_CAPABILITY.to_owned()));
    assert!(info
        .capabilities
        .contains(&durable_nats::engine::TASK_VERSION_ROUTING_CAPABILITY.to_owned()));
}

#[test]
fn long_worker_groups_use_the_existing_digest_form_before_the_version() {
    let group = "g".repeat(1_025);
    assert_eq!(
        durable_nats::stream::versioned_worker_subject(&group, "v2"),
        format!("{}.v2", durable_nats::stream::worker_subject(&group))
    );
    assert!(durable_nats::stream::worker_subject(&group).starts_with("workers.w1="));
    let reserved = "w1=short";
    assert!(durable_nats::stream::worker_subject(reserved).starts_with("workers.w1="));
    assert_ne!(
        durable_nats::stream::worker_subject(reserved),
        format!("workers.{reserved}")
    );
    assert_eq!(
        durable_nats::stream::versioned_queue_group("charge", "v2"),
        "charge.v2"
    );
}

fn conformance_file(name: &str) -> Json {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("conformance")
        .join(name);
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn version_tag_vectors_match_the_engine() {
    let fixture = conformance_file("wire_vectors.json");
    for case in fixture["versionTagVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let version = case["version"].as_str().unwrap();
        let accepted = durable_nats::protocol::validate_function_version(version).is_ok();
        assert_eq!(
            accepted,
            case["engine"]["action"] == "accept",
            "{id}: {case}"
        );
    }
}

#[test]
fn acquire_declaration_vectors_match_the_engine() {
    let fixture = conformance_file("wire_vectors.json");
    for (index, case) in fixture["acquireDeclarationVectors"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let id = case["id"].as_str().unwrap();
        let mut state = OriginState::new(ORIGIN);
        let run_id = format!("run-{index}");
        if case["tagged"].as_bool().unwrap() {
            assert_eq!(
                create_versioned(&mut state, &run_id, "work", "v2")["head"]["status"],
                200,
                "{id}"
            );
        } else {
            assert_eq!(
                create_legacy(&mut state, &run_id, "work")["head"]["status"],
                200,
                "{id}"
            );
        }
        let mut data = json!({
            "id": run_id,
            "version": 0,
            "pid": "worker-test",
            "ttl": 5_000,
        });
        if let Some(declaration) = case.get("declaration") {
            data["declaration"] = declaration.clone();
        }
        let response = call(&mut state, "task.acquire", data);
        if case["engine"]["action"] == "accept" {
            assert_eq!(response["head"]["status"], 200, "{id}: {response}");
        } else {
            assert_eq!(response["head"]["status"], 409, "{id}: {response}");
            assert_eq!(
                response["data"]["reason"], case["engine"]["reason"],
                "{id}: {response}"
            );
        }
    }
}

#[test]
fn announce_vectors_match_the_engine() {
    let fixture = conformance_file("wire_vectors.json");
    for (index, case) in fixture["announceVectors"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let id = case["id"].as_str().unwrap();
        let mut state = OriginState::new(ORIGIN);
        let run_id = format!("announce-{index}");
        assert_eq!(
            create_versioned(&mut state, &run_id, "work", "v2")["head"]["status"],
            200,
            "{id}"
        );
        let mut data = json!({"group": case["group"]});
        if let Some(declaration) = case.get("declaration") {
            data["declaration"] = declaration.clone();
        }
        let response = call(&mut state, "worker.announce", data);
        let expected = if case["engine"]["action"] == "accept" {
            200
        } else {
            400
        };
        assert_eq!(response["head"]["status"], expected, "{id}: {response}");
    }
}

#[test]
fn version_transport_vectors_preserve_declaration_and_announce() {
    use durable_nats::connectrpc::proto::durable_nats::v1::{
        TaskServiceAcquireRequest, WorkerServiceAnnounceRequest,
    };

    let fixture = conformance_file("transport_vectors.json");
    for case in fixture["versionTransportVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let kind = case["kind"].as_str().unwrap();
        let body = case["httpBody"].clone();
        let declaration_json = |declaration: &[durable_nats::connectrpc::proto::durable_nats::v1::WorkerFunction]| {
            declaration
                .iter()
                .map(|pair| {
                    let mut value = json!({"function": pair.function});
                    if let Some(version) = pair.version.as_deref() {
                        value["version"] = json!(version);
                    }
                    value
                })
                .collect::<Vec<_>>()
        };
        let translated = match kind {
            "task.acquire" => {
                let request: TaskServiceAcquireRequest = serde_json::from_value(body).unwrap();
                let mut data = json!({
                    "id": request.id,
                    "version": request.version,
                    "pid": request.pid,
                    "ttl": request.ttl,
                });
                if !request.declaration.is_empty() {
                    data["declaration"] = json!(declaration_json(&request.declaration));
                }
                data
            }
            "worker.announce" => {
                let request: WorkerServiceAnnounceRequest = serde_json::from_value(body).unwrap();
                let mut data = json!({"group": request.group});
                if !request.declaration.is_empty() {
                    data["declaration"] = json!(declaration_json(&request.declaration));
                }
                data
            }
            other => panic!("{id}: unknown kind {other}"),
        };
        assert_eq!(translated, case["natsData"], "{id}");
    }
}
