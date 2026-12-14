//! Debug-endpoint and dispatch logic tests.
//!
//! Most debug handlers require live NATS kv/js connections and are therefore
//! not unit-testable here. This file focuses on:
//!   1. `dispatch` returning 501 for debug.* when debug=false.
//!   2. `dispatch` returning 501 for debug.* even when debug=true (because the
//!      async path lives in server.rs and `dispatch` is sync-only).
//!   3. `apply_timeouts` invariants: idempotent, only affects pending promises
//!      whose timeoutAt <= now.
//!

use durable_nats::handler::dispatch;
use durable_nats::promises::apply_promise_create;
use durable_nats::promises::apply_timeouts;
use durable_nats::protocol::{PromiseCreateData, RawRequest, RequestHead, Tags, Value, VERSION};
use durable_nats::store::OriginState;
use serde_json::{value::RawValue, Value as JsonValue};

// ---- helpers ----

fn fresh_state() -> OriginState {
    OriginState::new("test-origin")
}

fn make_debug_request(kind: &str) -> RawRequest {
    RawRequest {
        kind: kind.to_owned(),
        head: RequestHead {
            corr_id: "test-corr".to_owned(),
            version: VERSION.to_owned(),
            origin: String::new(),
            debug_time: None,
        },
        data: RawValue::from_string(r#"{"time":0}"#.to_owned()).unwrap(),
    }
}

fn parse_response(bytes: &[u8]) -> JsonValue {
    serde_json::from_slice(bytes).unwrap()
}

// ---- dispatch returns 501 for debug.* (architectural invariant) ----

/// Architectural note: `dispatch` is a synchronous function.  All debug.*
/// requests that require async I/O (kv reads, js publishes) are handled by
/// `server::handle_debug_request`, which calls the async debug module
/// directly and never goes through the sync `dispatch` path.  Therefore
/// `dispatch` always returns 501 for any debug.* kind, regardless of the
/// `debug` flag value.  This test pins that architectural choice.
#[test]
fn dispatch_returns_501_for_debug_tick_when_debug_false() {
    let mut state = fresh_state();
    let req = make_debug_request("debug.tick");
    let resp = dispatch(&mut state, &req, None, None, 1_000, false);
    let v = parse_response(resp.as_ref().unwrap());
    assert_eq!(
        v["head"]["status"], 501,
        "debug.tick must return 501 when debug=false"
    );
}

#[test]
fn dispatch_returns_501_for_debug_start_when_debug_false() {
    let mut state = fresh_state();
    let req = make_debug_request("debug.start");
    let resp = dispatch(&mut state, &req, None, None, 1_000, false);
    let v = parse_response(resp.as_ref().unwrap());
    assert_eq!(v["head"]["status"], 501);
}

#[test]
fn dispatch_returns_501_for_debug_stop_when_debug_false() {
    let mut state = fresh_state();
    let req = make_debug_request("debug.stop");
    let resp = dispatch(&mut state, &req, None, None, 1_000, false);
    let v = parse_response(resp.as_ref().unwrap());
    assert_eq!(v["head"]["status"], 501);
}

#[test]
fn dispatch_returns_501_for_debug_reset_when_debug_false() {
    let mut state = fresh_state();
    let req = make_debug_request("debug.reset");
    let resp = dispatch(&mut state, &req, None, None, 1_000, false);
    let v = parse_response(resp.as_ref().unwrap());
    assert_eq!(v["head"]["status"], 501);
}

#[test]
fn dispatch_returns_501_for_debug_snap_when_debug_false() {
    let mut state = fresh_state();
    let req = make_debug_request("debug.snap");
    let resp = dispatch(&mut state, &req, None, None, 1_000, false);
    let v = parse_response(resp.as_ref().unwrap());
    assert_eq!(v["head"]["status"], 501);
}

/// Even when debug=true, `dispatch` returns 501 for debug.* because the real
/// async debug handlers are wired in `server::handle_debug_request`, not in
/// this sync dispatch function.
#[test]
fn dispatch_returns_501_for_debug_tick_even_when_debug_true() {
    let mut state = fresh_state();
    let req = make_debug_request("debug.tick");
    let resp = dispatch(&mut state, &req, None, None, 1_000, true);
    let v = parse_response(resp.as_ref().unwrap());
    // The sync dispatch path always returns 501 for debug.*; actual handlers live in server.rs.
    assert_eq!(
        v["head"]["status"], 501,
        "debug.tick returns 501 even with debug=true in sync dispatch"
    );
}

// ---- apply_timeouts invariants ----

fn create_promise(state: &mut OriginState, id: &str, timeout_at: i64, now: i64) {
    let data = PromiseCreateData {
        id: id.to_owned(),
        timeout_at: Some(timeout_at),
        param: Value::default(),
        tags: Tags(std::collections::HashMap::new()),
    };
    apply_promise_create(state, &data, now, now);
}

#[test]
fn apply_timeouts_only_affects_pending_promises_whose_timeout_at_lte_now() {
    let mut state = fresh_state();

    // Create 3 promises at different timeouts
    create_promise(&mut state, "early", 500, 1_000); // expired (timeout in past rel to now=1000 but we force pending)
    create_promise(&mut state, "future", 99_999, 1_000); // not expired
    create_promise(&mut state, "exact", 1_000, 1_000); // expired (timeout == now)

    // Force "early" back to pending (it may have been settled immediately)
    state.promises.get_mut("early").unwrap().state = "pending".to_owned();
    state.promises.get_mut("early").unwrap().timeout_at = 500;
    // Force "exact" back to pending
    state.promises.get_mut("exact").unwrap().state = "pending".to_owned();
    state.promises.get_mut("exact").unwrap().timeout_at = 1_000;

    apply_timeouts(&mut state, 1_000);

    assert_eq!(
        state.promises["early"].state, "rejected_timedout",
        "early must be expired"
    );
    assert_eq!(
        state.promises["exact"].state, "rejected_timedout",
        "exact (timeout==now) must be expired"
    );
    assert_eq!(
        state.promises["future"].state, "pending",
        "future must remain pending"
    );
}

#[test]
fn apply_timeouts_is_idempotent_calling_twice_is_safe() {
    let mut state = fresh_state();
    create_promise(&mut state, "idem1", 500, 1_000);
    state.promises.get_mut("idem1").unwrap().state = "pending".to_owned();
    state.promises.get_mut("idem1").unwrap().timeout_at = 500;

    apply_timeouts(&mut state, 1_000);
    let state_after_first = state.promises["idem1"].state.clone();

    apply_timeouts(&mut state, 1_000);
    assert_eq!(
        state.promises["idem1"].state, state_after_first,
        "calling apply_timeouts twice must be idempotent"
    );
}

#[test]
fn apply_timeouts_does_not_affect_already_settled_promises() {
    let mut state = fresh_state();
    create_promise(&mut state, "settled1", 500, 1_000);
    // Promise was immediately settled to rejected_timedout
    assert_eq!(state.promises["settled1"].state, "rejected_timedout");

    // Manually set to "resolved" to test that apply_timeouts doesn't re-settle
    state.promises.get_mut("settled1").unwrap().state = "resolved".to_owned();

    apply_timeouts(&mut state, 1_000);

    assert_eq!(
        state.promises["settled1"].state, "resolved",
        "settled promise must not be re-settled"
    );
}

#[test]
fn apply_timeouts_does_not_expire_promises_with_timeout_in_future() {
    let mut state = fresh_state();
    create_promise(&mut state, "notyet", 5_000, 1_000);

    apply_timeouts(&mut state, 1_000);

    assert_eq!(
        state.promises["notyet"].state, "pending",
        "promise with future timeout must remain pending"
    );
}

// ---- dispatch handles unknown kinds gracefully ----

#[test]
fn dispatch_returns_400_for_unknown_kind() {
    let mut state = fresh_state();
    let req = RawRequest {
        kind: "unknown.kind".to_owned(),
        head: RequestHead {
            corr_id: "c".to_owned(),
            version: VERSION.to_owned(),
            origin: String::new(),
            debug_time: None,
        },
        data: RawValue::from_string("{}".to_owned()).unwrap(),
    };
    let resp = dispatch(&mut state, &req, None, None, 1_000, false);
    let v = parse_response(resp.as_ref().unwrap());
    assert_eq!(v["head"]["status"], 400);
}

// ---- dispatch applies timeouts before routing ----

#[test]
fn dispatch_applies_timeouts_before_routing() {
    // A pending promise with timeout in the past must be expired by the time
    // the handler runs (applyTimeouts is called at the top of dispatch).
    let mut state = fresh_state();
    create_promise(&mut state, "pre-expire", 500, 1_000);
    // Force back to pending
    state.promises.get_mut("pre-expire").unwrap().state = "pending".to_owned();
    state.promises.get_mut("pre-expire").unwrap().timeout_at = 500;

    // Issue a promise.get request: dispatch will call apply_timeouts(now=2000) first.
    let req = RawRequest {
        kind: "promise.get".to_owned(),
        head: RequestHead {
            corr_id: "c".to_owned(),
            version: VERSION.to_owned(),
            origin: String::new(),
            debug_time: None,
        },
        data: RawValue::from_string(r#"{"id":"pre-expire"}"#.to_owned()).unwrap(),
    };
    let resp = dispatch(&mut state, &req, None, None, 2_000, false);
    let v = parse_response(resp.as_ref().unwrap());

    assert_eq!(v["head"]["status"], 200);
    // The promise must have been expired before the get handler ran
    assert_eq!(v["data"]["promise"]["state"], "rejected_timedout");
}

#[test]
fn an_early_promise_timeout_rearms_the_timeout() {
    let mut state = fresh_state();
    create_promise(&mut state, "sleep", 5_000, 1_000);
    state.timeouts.clear();

    let req = RawRequest {
        kind: "promise.timeout".to_owned(),
        head: RequestHead {
            corr_id: "c".to_owned(),
            version: VERSION.to_owned(),
            origin: String::new(),
            debug_time: None,
        },
        data: RawValue::from_string(r#"{"id":"sleep","timeoutAt":5000}"#.to_owned()).unwrap(),
    };
    dispatch(&mut state, &req, None, None, 4_500, false);

    assert_eq!(state.promises["sleep"].state, "pending");
    let subject = durable_nats::stream::promise_timeout_subject(&state.origin, "sleep");
    assert!(state
        .timeouts
        .iter()
        .any(|t| t.subject == subject && t.op == "publish"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn reattached_watcher_releases_outboxes_after_missed_debug_stop() -> anyhow::Result<()> {
    use durable_nats::{debug::DebugMode, protocol::TASK_RETRY_TTL, server, stream};
    use std::time::Duration;
    use testcontainers::{
        core::{IntoContainerPort, WaitFor},
        runners::AsyncRunner,
        GenericImage, ImageExt,
    };
    use tokio::sync::{oneshot, watch};

    let container = GenericImage::new("nats", "2.14.6")
        .with_exposed_port(4222.tcp())
        .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
        .with_cmd(["-js"])
        .start()
        .await?;
    let port = container.get_host_port_ipv4(4222).await?;
    let url = format!("nats://127.0.0.1:{port}");
    let nc = async_nats::connect(&url).await?;
    let js = async_nats::jetstream::new(nc.clone());
    stream::ensure_stream(&js, 1).await?;
    let kv = stream::ensure_kv(&js).await?;

    // Recreate the gap between losing a watch and attaching its replacement.
    // The process remembers debug.start, but debug.stop committed in the gap.
    let mode = DebugMode::default();
    kv.put(stream::DEBUG_KEY, "1".into()).await?;
    mode.set(true);
    kv.delete(stream::DEBUG_KEY).await?;
    let (stop, rx) = watch::channel(true);
    let (ready, started) = oneshot::channel();
    let serving = tokio::spawn(server::serve_with_debug_flag(
        rx,
        nc,
        js,
        url,
        TASK_RETRY_TTL,
        1,
        vec![],
        true,
        mode.clone(),
        Some(ready),
    ));
    tokio::time::timeout(Duration::from_secs(10), started).await??;
    let released = tokio::time::timeout(Duration::from_secs(3), async {
        while mode.is_active() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok();
    stop.send(false)?;
    tokio::time::timeout(Duration::from_secs(10), serving).await???;
    assert!(
        released,
        "missed debug.stop still blocks publication after watch reattachment"
    );
    Ok(())
}
