//! Tests for the promise.search, task.search, and schedule.search operations.
//!
//! No NATS server or Docker is required. Every test drives the pure
//! state-machine layer directly, as spec_conformance_fixes_test.rs does.

use std::collections::HashMap;

use durable_nats::handler::dispatch;
use durable_nats::protocol::{RawRequest, RequestHead, VERSION};
use durable_nats::store::{OriginState, StoredPromise, StoredSchedule, StoredTask};
use serde_json::{json, Value as JsonValue};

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

fn dispatch_kind(state: &mut OriginState, kind: &str, data: JsonValue) -> JsonValue {
    let req = RawRequest {
        kind: kind.to_owned(),
        head: make_head("c1"),
        data: serde_json::value::RawValue::from_string(data.to_string()).unwrap(),
    };
    let resp = dispatch(state, &req, None, None, 1_000, false).unwrap();
    serde_json::from_slice(&resp).unwrap()
}

fn insert_promise(
    state: &mut OriginState,
    id: &str,
    promise_state: &str,
    tags: HashMap<String, String>,
) {
    state.promises.insert(
        id.to_owned(),
        StoredPromise {
            id: id.to_owned(),
            state: promise_state.to_owned(),
            param: Default::default(),
            value: Default::default(),
            tags,
            timeout_at: 1_000_000,
            created_at: 1_000,
            settled_at: None,
            settlement_seq: None,
        },
    );
}

fn insert_task(state: &mut OriginState, id: &str, task_state: &str) {
    state.tasks.insert(
        id.to_owned(),
        StoredTask {
            id: id.to_owned(),
            state: task_state.to_owned(),
            version: 1,
            resumes: Vec::new(),
            ttl: None,
            pid: None,
            timeout_at: None,
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        },
    );
}

fn insert_schedule(state: &mut OriginState, id: &str) {
    state.schedules.insert(
        id.to_owned(),
        StoredSchedule {
            catch_up_until: None,
            id: id.to_owned(),
            cron: "* * * * *".to_owned(),
            promise_id: format!("{id}-{{id}}"),
            promise_timeout: 60_000,
            promise_param: Default::default(),
            promise_tags: HashMap::new(),
            created_at: 1_000,
            next_run_at: 60_000,
            last_run_at: None,
            token: String::new(),
        },
    );
}

fn ids_of(resp: &JsonValue, key: &str) -> Vec<String> {
    resp["data"][key]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_str().unwrap().to_owned())
        .collect()
}

// ---- empty results ----

#[test]
fn promise_search_empty_state_returns_empty_list() {
    let mut state = fresh_state();
    let resp = dispatch_kind(&mut state, "promise.search", json!({}));
    assert_eq!(resp["head"]["status"], 200);
    assert_eq!(resp["data"]["promises"].as_array().unwrap().len(), 0);
    assert!(resp["data"].get("cursor").is_none());
}

#[test]
fn task_search_empty_state_returns_empty_list() {
    let mut state = fresh_state();
    let resp = dispatch_kind(&mut state, "task.search", json!({}));
    assert_eq!(resp["head"]["status"], 200);
    assert_eq!(resp["data"]["tasks"].as_array().unwrap().len(), 0);
    assert!(resp["data"].get("cursor").is_none());
}

#[test]
fn schedule_search_empty_state_returns_empty_list() {
    let mut state = fresh_state();
    let resp = dispatch_kind(&mut state, "schedule.search", json!({}));
    assert_eq!(resp["head"]["status"], 200);
    assert_eq!(resp["data"]["schedules"].as_array().unwrap().len(), 0);
    assert!(resp["data"].get("cursor").is_none());
}

// ---- state filters ----

#[test]
fn promise_search_filters_by_state() {
    let mut state = fresh_state();
    insert_promise(&mut state, "p1", "pending", HashMap::new());
    insert_promise(&mut state, "p2", "resolved", HashMap::new());
    insert_promise(&mut state, "p3", "pending", HashMap::new());

    let resp = dispatch_kind(&mut state, "promise.search", json!({"state": "pending"}));
    assert_eq!(resp["head"]["status"], 200);
    assert_eq!(ids_of(&resp, "promises"), vec!["p1", "p3"]);
}

#[test]
fn task_search_filters_by_state() {
    let mut state = fresh_state();
    insert_task(&mut state, "t1", "pending");
    insert_task(&mut state, "t2", "acquired");
    insert_task(&mut state, "t3", "pending");

    let resp = dispatch_kind(&mut state, "task.search", json!({"state": "pending"}));
    assert_eq!(resp["head"]["status"], 200);
    assert_eq!(ids_of(&resp, "tasks"), vec!["t1", "t3"]);
}

#[test]
fn promise_search_invalid_state_returns_400() {
    let mut state = fresh_state();
    let resp = dispatch_kind(&mut state, "promise.search", json!({"state": "bogus"}));
    assert_eq!(resp["head"]["status"], 400);
}

#[test]
fn task_search_invalid_state_returns_400() {
    let mut state = fresh_state();
    let resp = dispatch_kind(&mut state, "task.search", json!({"state": "bogus"}));
    assert_eq!(resp["head"]["status"], 400);
}

// ---- tag subset filter ----

#[test]
fn promise_search_tag_filter_extra_tags_still_match() {
    let mut state = fresh_state();
    let mut tags = HashMap::new();
    tags.insert("env".to_owned(), "prod".to_owned());
    tags.insert("team".to_owned(), "payments".to_owned());
    insert_promise(&mut state, "p1", "pending", tags);
    insert_promise(&mut state, "p2", "pending", HashMap::new());

    let resp = dispatch_kind(
        &mut state,
        "promise.search",
        json!({"tags": {"env": "prod"}}),
    );
    assert_eq!(resp["head"]["status"], 200);
    assert_eq!(ids_of(&resp, "promises"), vec!["p1"]);
}

#[test]
fn promise_search_tag_filter_non_matching_value_excludes() {
    let mut state = fresh_state();
    let mut tags = HashMap::new();
    tags.insert("env".to_owned(), "staging".to_owned());
    insert_promise(&mut state, "p1", "pending", tags);

    let resp = dispatch_kind(
        &mut state,
        "promise.search",
        json!({"tags": {"env": "prod"}}),
    );
    assert_eq!(resp["head"]["status"], 200);
    assert_eq!(ids_of(&resp, "promises"), Vec::<String>::new());
}

#[test]
fn promise_search_tag_filter_missing_key_excludes() {
    let mut state = fresh_state();
    insert_promise(&mut state, "p1", "pending", HashMap::new());

    let resp = dispatch_kind(
        &mut state,
        "promise.search",
        json!({"tags": {"env": "prod"}}),
    );
    assert_eq!(resp["head"]["status"], 200);
    assert_eq!(ids_of(&resp, "promises"), Vec::<String>::new());
}

#[test]
fn promise_search_inventory_token_rejects_mutation_after_first_page() {
    let mut state = fresh_state();
    state.revision = 7;
    insert_promise(&mut state, "p1", "pending", HashMap::new());
    insert_promise(&mut state, "p2", "pending", HashMap::new());

    let first = dispatch_kind(
        &mut state,
        "promise.search",
        json!({"state": "pending", "limit": 1}),
    );
    assert_eq!(first["head"]["status"], 200);
    assert_eq!(first["data"]["inventoryRevision"], 7);
    assert_eq!(first["data"]["inventoryCount"], 2);
    assert_eq!(first["data"]["inventoryComplete"], false);
    let token = first["data"]["inventoryToken"].as_str().unwrap();
    let cursor = first["data"]["cursor"].as_str().unwrap();

    state.revision = 8;
    insert_promise(&mut state, "p3", "pending", HashMap::new());
    let second = dispatch_kind(
        &mut state,
        "promise.search",
        json!({
            "state": "pending",
            "limit": 1,
            "cursor": cursor,
            "inventoryToken": token,
        }),
    );
    assert_eq!(second["head"]["status"], 409);
}

// ---- ordering ----

#[test]
fn promise_search_orders_ascending_by_id() {
    let mut state = fresh_state();
    for id in ["p3", "p1", "p2"] {
        insert_promise(&mut state, id, "pending", HashMap::new());
    }
    let resp = dispatch_kind(&mut state, "promise.search", json!({}));
    assert_eq!(ids_of(&resp, "promises"), vec!["p1", "p2", "p3"]);
}

#[test]
fn task_search_orders_ascending_by_id() {
    let mut state = fresh_state();
    for id in ["t3", "t1", "t2"] {
        insert_task(&mut state, id, "pending");
    }
    let resp = dispatch_kind(&mut state, "task.search", json!({}));
    assert_eq!(ids_of(&resp, "tasks"), vec!["t1", "t2", "t3"]);
}

#[test]
fn schedule_search_orders_ascending_by_id() {
    let mut state = fresh_state();
    for id in ["s3", "s1", "s2"] {
        insert_schedule(&mut state, id);
    }
    let resp = dispatch_kind(&mut state, "schedule.search", json!({}));
    assert_eq!(ids_of(&resp, "schedules"), vec!["s1", "s2", "s3"]);
}

// ---- pagination ----

#[test]
fn promise_search_paginates_across_three_pages_with_no_dupes_or_gaps() {
    let mut state = fresh_state();
    let mut expected_ids: Vec<String> = Vec::new();
    for i in 0..25 {
        let id = format!("p{:03}", i);
        expected_ids.push(id.clone());
        insert_promise(&mut state, &id, "pending", HashMap::new());
    }
    expected_ids.sort();

    let mut collected: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let mut payload = json!({"limit": 10});
        if let Some(c) = &cursor {
            payload["cursor"] = json!(c);
        }
        let resp = dispatch_kind(&mut state, "promise.search", payload);
        assert_eq!(resp["head"]["status"], 200);
        let page_ids = ids_of(&resp, "promises");
        pages += 1;
        collected.extend(page_ids);
        cursor = resp["data"]["cursor"].as_str().map(|s| s.to_owned());
        if cursor.is_none() {
            break;
        }
        assert!(pages <= 10, "pagination did not terminate");
    }

    assert_eq!(pages, 3, "expected 3 pages for 25 items at limit 10");
    assert_eq!(collected, expected_ids);
    let mut dedup = collected.clone();
    dedup.sort();
    dedup.dedup();
    assert_eq!(dedup.len(), collected.len(), "must not contain duplicates");
}

#[test]
fn promise_search_last_page_omits_cursor_when_not_full() {
    let mut state = fresh_state();
    for i in 0..5 {
        insert_promise(&mut state, &format!("p{i}"), "pending", HashMap::new());
    }
    let resp = dispatch_kind(&mut state, "promise.search", json!({"limit": 10}));
    assert_eq!(resp["head"]["status"], 200);
    assert_eq!(resp["data"]["promises"].as_array().unwrap().len(), 5);
    assert!(resp["data"].get("cursor").is_none());
}

#[test]
fn promise_search_full_page_exactly_matching_remaining_omits_cursor() {
    let mut state = fresh_state();
    for i in 0..5 {
        insert_promise(&mut state, &format!("p{i}"), "pending", HashMap::new());
    }
    let resp = dispatch_kind(&mut state, "promise.search", json!({"limit": 5}));
    assert_eq!(resp["head"]["status"], 200);
    assert_eq!(resp["data"]["promises"].as_array().unwrap().len(), 5);
    assert!(resp["data"].get("cursor").is_none());
}

#[test]
fn task_search_paginates_with_cursor_round_trip() {
    let mut state = fresh_state();
    let mut expected_ids: Vec<String> = Vec::new();
    for i in 0..7 {
        let id = format!("t{i}");
        expected_ids.push(id.clone());
        insert_task(&mut state, &id, "pending");
    }
    expected_ids.sort();

    let first = dispatch_kind(&mut state, "task.search", json!({"limit": 3}));
    assert_eq!(ids_of(&first, "tasks").len(), 3);
    let cursor = first["data"]["cursor"].as_str().unwrap().to_owned();

    let second = dispatch_kind(
        &mut state,
        "task.search",
        json!({"limit": 3, "cursor": cursor}),
    );
    assert_eq!(ids_of(&second, "tasks").len(), 3);
    let cursor2 = second["data"]["cursor"].as_str().unwrap().to_owned();

    let third = dispatch_kind(
        &mut state,
        "task.search",
        json!({"limit": 3, "cursor": cursor2}),
    );
    assert_eq!(ids_of(&third, "tasks").len(), 1);
    assert!(third["data"].get("cursor").is_none());

    let mut all = ids_of(&first, "tasks");
    all.extend(ids_of(&second, "tasks"));
    all.extend(ids_of(&third, "tasks"));
    assert_eq!(all, expected_ids);
}

#[test]
fn schedule_search_paginates_with_cursor_round_trip() {
    let mut state = fresh_state();
    let mut expected_ids: Vec<String> = Vec::new();
    for i in 0..7 {
        let id = format!("s{i}");
        expected_ids.push(id.clone());
        insert_schedule(&mut state, &id);
    }
    expected_ids.sort();

    let first = dispatch_kind(&mut state, "schedule.search", json!({"limit": 4}));
    assert_eq!(ids_of(&first, "schedules").len(), 4);
    let cursor = first["data"]["cursor"].as_str().unwrap().to_owned();

    let second = dispatch_kind(
        &mut state,
        "schedule.search",
        json!({"limit": 4, "cursor": cursor}),
    );
    assert_eq!(ids_of(&second, "schedules").len(), 3);
    assert!(second["data"].get("cursor").is_none());

    let mut all = ids_of(&first, "schedules");
    all.extend(ids_of(&second, "schedules"));
    assert_eq!(all, expected_ids);
}

// ---- limit boundaries ----

#[test]
fn promise_search_limit_above_cap_behaves_as_1000() {
    let mut state = fresh_state();
    for i in 0..5 {
        insert_promise(&mut state, &format!("p{i}"), "pending", HashMap::new());
    }
    let resp = dispatch_kind(&mut state, "promise.search", json!({"limit": 5000}));
    assert_eq!(resp["head"]["status"], 200);
    assert_eq!(resp["data"]["promises"].as_array().unwrap().len(), 5);
    assert!(resp["data"].get("cursor").is_none());
}

#[test]
fn promise_search_limit_below_one_returns_400() {
    let mut state = fresh_state();
    let resp = dispatch_kind(&mut state, "promise.search", json!({"limit": 0}));
    assert_eq!(resp["head"]["status"], 400);
}

#[test]
fn task_search_limit_below_one_returns_400() {
    let mut state = fresh_state();
    let resp = dispatch_kind(&mut state, "task.search", json!({"limit": -1}));
    assert_eq!(resp["head"]["status"], 400);
}

#[test]
fn schedule_search_limit_below_one_returns_400() {
    let mut state = fresh_state();
    let resp = dispatch_kind(&mut state, "schedule.search", json!({"limit": 0}));
    assert_eq!(resp["head"]["status"], 400);
}

#[test]
fn promise_search_default_limit_is_100() {
    let mut state = fresh_state();
    for i in 0..150 {
        insert_promise(&mut state, &format!("p{:04}", i), "pending", HashMap::new());
    }
    let resp = dispatch_kind(&mut state, "promise.search", json!({}));
    assert_eq!(resp["head"]["status"], 200);
    assert_eq!(resp["data"]["promises"].as_array().unwrap().len(), 100);
    assert!(resp["data"]["cursor"].as_str().is_some());
}
