//! Journal walking and run listing against the real state machine's get and
//! search handlers. No NATS server or Docker is required.

use std::collections::HashMap;

use durable_nats::handler::dispatch;
use durable_nats::journal::{self, EntryKind, PromiseSource, SearchPage, SearchQuery, Separator};
use durable_nats::promises::{handle_promise_get, handle_promise_search};
use durable_nats::protocol::{
    Promise, PromiseGetData, PromiseSearchData, RawRequest, RequestHead, Value, VERSION,
};
use durable_nats::store::{OriginState, StoredPromise};

struct StateSource(OriginState);

fn head() -> RequestHead {
    RequestHead {
        corr_id: "c1".to_owned(),
        version: VERSION.to_owned(),
        origin: String::new(),
        debug_time: None,
    }
}

impl PromiseSource for StateSource {
    async fn get(&self, id: &str) -> anyhow::Result<Option<Promise>> {
        let body = handle_promise_get(&self.0, &head(), &PromiseGetData { id: id.to_owned() }, 0);
        let env: serde_json::Value = serde_json::from_slice(&body)?;
        if env["head"]["status"] == 404 {
            return Ok(None);
        }
        Ok(Some(serde_json::from_value(
            env["data"]["promise"].clone(),
        )?))
    }

    async fn search(&self, query: &SearchQuery) -> anyhow::Result<SearchPage> {
        let data = PromiseSearchData {
            state: query.state.clone(),
            tags: Some(query.tags.clone()),
            limit: query.limit,
            cursor: query.cursor.clone(),
            inventory_token: None,
        };
        let body = handle_promise_search(&self.0, &head(), &data, 0);
        let env: serde_json::Value = serde_json::from_slice(&body)?;
        let promises = serde_json::from_value(env["data"]["promises"].clone())?;
        let cursor = env["data"]["cursor"].as_str().map(str::to_owned);
        Ok(SearchPage { promises, cursor })
    }
}

fn put(
    state: &mut OriginState,
    id: &str,
    promise_state: &str,
    tags: &[(&str, &str)],
    data: Option<&str>,
) {
    state.promises.insert(
        id.to_owned(),
        StoredPromise {
            id: id.to_owned(),
            state: promise_state.to_owned(),
            param: Value::default(),
            value: Value {
                headers: None,
                data: data.map(str::to_owned),
            },
            tags: tags
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<HashMap<_, _>>(),
            timeout_at: 1_000_000,
            created_at: 1_000,
            settled_at: None,
            settlement_seq: None,
        },
    );
}

#[tokio::test]
async fn walks_a_run_through_the_real_search_cursor() {
    let mut state = OriginState::new("test-origin");
    put(
        &mut state,
        "run",
        "pending",
        &[("workflow:fn", "checkout")],
        None,
    );
    put(
        &mut state,
        "run/0",
        "resolved",
        &[("workflow:fn", "charge")],
        Some("NDI="),
    );
    put(
        &mut state,
        "run/1",
        "resolved",
        &[("workflow:timer", "true")],
        None,
    );
    put(
        &mut state,
        "run/2",
        "pending",
        &[("workflow:fn", "ship")],
        None,
    );
    for n in 0..1100 {
        put(
            &mut state,
            &format!("run/version/change-{n:04}"),
            "resolved",
            &[("workflow:version", "x")],
            Some("MQ=="),
        );
    }
    put(
        &mut state,
        "run/inflight/0",
        "resolved",
        &[("workflow:marker", "inflight")],
        None,
    );
    put(
        &mut state,
        "run/inflight/1",
        "pending",
        &[("workflow:marker", "inflight")],
        None,
    );
    put(
        &mut state,
        "other",
        "pending",
        &[("workflow:fn", "checkout")],
        None,
    );

    let found = journal::walk(&StateSource(state), "run")
        .await
        .unwrap()
        .unwrap();

    assert_eq!(found.layout, Some(Separator::Slash));
    let kinds: Vec<EntryKind> = found.entries.iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        vec![EntryKind::Call, EntryKind::Sleep, EntryKind::Call]
    );
    assert_eq!(found.entries[0].value.as_str(), "42");
    assert_eq!(found.versions.len(), 1100);
    assert_eq!(found.versions[0].value.as_str(), "1");
    assert_eq!(found.inflight.len(), 2);
    assert_eq!(found.inflight[1].state, "pending");
}

#[tokio::test]
async fn lists_pending_roots_of_a_function() {
    let mut state = OriginState::new("test-origin");
    put(
        &mut state,
        "a",
        "pending",
        &[("workflow:fn", "checkout")],
        None,
    );
    put(
        &mut state,
        "a.0",
        "pending",
        &[("workflow:fn", "checkout"), ("workflow:parent", "a")],
        None,
    );
    put(
        &mut state,
        "b",
        "resolved",
        &[("workflow:fn", "checkout")],
        None,
    );
    put(
        &mut state,
        "c",
        "pending",
        &[("workflow:fn", "refund")],
        None,
    );

    let runs = journal::list_runs(&StateSource(state), "checkout", Some("pending"))
        .await
        .unwrap();

    let ids: Vec<&str> = runs.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, vec!["a"]);
}

#[tokio::test]
async fn unknown_root_yields_none() {
    let state = OriginState::new("test-origin");
    assert!(journal::walk(&StateSource(state), "nope")
        .await
        .unwrap()
        .is_none());
}

#[test]
fn run_inspect_uses_retained_callback_edges() {
    let mut state = OriginState::new("test-origin");
    put(
        &mut state,
        "run",
        "pending",
        &[("workflow:fn", "checkout")],
        None,
    );
    put(
        &mut state,
        "approval-7",
        "pending",
        &[("workflow:external", "true")],
        None,
    );
    state
        .callbacks
        .insert("approval-7".to_owned(), vec!["run".to_owned()]);
    let request = RawRequest {
        kind: "run.inspect".to_owned(),
        head: head(),
        data: serde_json::value::RawValue::from_string(r#"{"id":"run"}"#.to_owned()).unwrap(),
    };

    let response = dispatch(&mut state, &request, None, None, 1_500, false).unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&response).unwrap();

    assert_eq!(envelope["head"]["status"], 200);
    assert_eq!(envelope["data"]["observedAt"], 1_500);
    assert_eq!(envelope["data"]["reason"]["kind"], "approval");
    assert_eq!(envelope["data"]["reason"]["waitId"], "approval-7");
}

#[test]
fn inspection_follows_recorded_approval_dependencies() {
    let mut state = OriginState::new("orders");
    for id in ["order", "order.december", "fulfillment"] {
        put(
            &mut state,
            id,
            "pending",
            &[("workflow:target", "warehouse")],
            None,
        );
    }
    for id in ["confirm-december", "order/0"] {
        put(
            &mut state,
            id,
            "pending",
            &[("workflow:external", "true")],
            None,
        );
    }
    state.callbacks.insert(
        "confirm-december".into(),
        vec!["order.december".into(), "fulfillment".into()],
    );
    state
        .callbacks
        .insert("fulfillment".into(), vec!["order.december".into()]);

    let unrelated = journal::inspect_state(&state, "order", 1000).unwrap();
    assert!(unrelated.observations.waits.is_empty());
    assert!(unrelated.reason.wait_id.is_none());

    let related = journal::inspect_state(&state, "order.december", 1000).unwrap();
    assert_eq!(related.reason.wait_id.as_deref(), Some("confirm-december"));
    assert_eq!(related.reason.wait_ids, ["confirm-december"]);
    assert_eq!(related.observations.waits.len(), 2);
    assert_eq!(related.observations.waits[0].awaiter, "fulfillment");
    assert_eq!(related.observations.waits[1].awaiter, "order.december");

    state
        .callbacks
        .insert("order.december".into(), vec!["fulfillment".into()]);
    let with_cycle = journal::inspect_state(&state, "order.december", 1000).unwrap();
    assert_eq!(with_cycle.observations.waits.len(), 2);
}
