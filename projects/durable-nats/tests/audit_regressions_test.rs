//! Regression tests for findings from the reference cross-check audit.
//! Each test pins a wire-format behavior that must not regress.

use durable_nats::schedules::eval_promise_id;
use validator::Validate;

#[test]
fn eval_promise_id_uses_go_template_syntax() {
    // Verifies `{{.id}}` and `{{.timestamp}}` substitution.
    assert_eq!(
        eval_promise_id("{{.id}}-{{.timestamp}}", "daily", 1_700_000_000_000),
        "daily-1700000000000"
    );
    // Unknown placeholders are passed through unchanged.
    assert_eq!(eval_promise_id("static-id", "ignored", 42), "static-id");
    assert_eq!(eval_promise_id("{{.unknown}}", "x", 0), "{{.unknown}}");
}

#[test]
fn promise_settle_state_rejects_arbitrary_strings() {
    use durable_nats::protocol::{PromiseSettleData, Value};

    let mut data = PromiseSettleData {
        id: "p".into(),
        state: "broken".into(),
        value: Value::default(),
    };
    assert!(data.validate().is_err(), "arbitrary state should fail");

    for ok in ["resolved", "rejected", "rejected_canceled"] {
        data.state = ok.into();
        assert!(data.validate().is_ok(), "state {ok:?} should pass");
    }
}

#[test]
fn task_heartbeat_accepts_empty_tasks_array() {
    use durable_nats::protocol::TaskHeartbeatData;

    let data = TaskHeartbeatData {
        pid: "p1".into(),
        tasks: vec![],
    };
    assert!(
        data.validate().is_ok(),
        "Go accepts empty heartbeat tasks ([] != nil); Rust must too"
    );
}

#[test]
fn task_heartbeat_rejects_invalid_items() {
    use durable_nats::protocol::{HeartbeatItem, TaskHeartbeatData};

    let data = TaskHeartbeatData {
        pid: "p1".into(),
        tasks: vec![HeartbeatItem {
            id: "".into(),
            version: 0,
        }],
    };
    assert!(
        data.validate().is_err(),
        "nested validation should reject items with empty id"
    );
}
