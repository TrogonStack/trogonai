use super::*;
use serde_json::json;

#[test]
fn task_projection_preserves_permission_and_live_run() {
    let task = task_from_legacy(&json!({
        "session": "session-1",
        "permission": {
            "epoch": 4,
            "session": "session-1",
            "tool_call": "call-1",
            "options": [{"option_id": "allow", "label": "Allow once", "kind": "allow_once"}],
            "response_option_id": "",
            "response_cancelled": false
        },
        "live_run": {
            "checkout": "/repo",
            "machine": "worker-1",
            "agent": "acp-agent",
            "liveness": "running",
            "terminal": "session-1",
            "diff": "",
            "result": ""
        }
    }))
    .unwrap();
    let permission = task.permission.as_option().expect("permission");
    assert_eq!(permission.tool_call, "call-1");
    assert_eq!(permission.options[0].label, "Allow once");
    assert_eq!(
        task.live_run.as_option().and_then(|run| run.machine.as_deref()),
        Some("worker-1")
    );
}

#[test]
fn permission_and_live_run_events_decode() {
    let permission = json!({
        "epoch": 4,
        "session": "session-1",
        "tool_call": "call-1",
        "options": [{"option_id": "allow", "label": "Allow once", "kind": "allow_once"}],
        "response_option_id": "",
        "response_cancelled": false
    });
    assert!(matches!(
        task_event_from_legacy(&json!({"event": "permission_requested", "permission": permission}))
            .unwrap()
            .event,
        Some(TaskEventCase::PermissionRequested(_))
    ));
    assert!(matches!(
        task_event_from_legacy(&json!({
            "event": "permission_answered",
            "epoch": 4,
            "session": "session-1",
            "tool_call": "call-1",
            "option_id": "allow",
            "cancelled": false
        }))
        .unwrap()
        .event,
        Some(TaskEventCase::PermissionAnswered(_))
    ));
    assert!(matches!(
        task_event_from_legacy(&json!({"event": "permission_cleared"}))
            .unwrap()
            .event,
        Some(TaskEventCase::PermissionCleared(_))
    ));
    assert!(matches!(
        task_event_from_legacy(&json!({
            "event": "live_run_recorded",
            "live_run": {"checkout": "/repo", "liveness": "running"}
        }))
        .unwrap()
        .event,
        Some(TaskEventCase::LiveRunRecorded(_))
    ));
    assert!(matches!(
        task_event_from_legacy(&json!({"event": "live_run_cleared"}))
            .unwrap()
            .event,
        Some(TaskEventCase::LiveRunCleared(_))
    ));
}

#[test]
fn permission_epoch_accepts_native_string_encoding() {
    let permission = v1::TaskPermission {
        operation: Some("Edit guide".into()),
        request_id: Some("review".into()),
        expires_at_ms: Some(12_345),
        epoch: 4,
        session: "session-1".into(),
        tool_call: "call-1".into(),
        options: vec![v1::TaskPermissionOption {
            option_id: "allow".into(),
            label: "Allow once".into(),
            kind: "allow_once".into(),
        }],
        ..Default::default()
    };
    let encoded = serde_json::to_value(&permission).unwrap();
    let decoded = task_permission_from_legacy(&encoded).unwrap();
    assert_eq!(decoded.epoch, 4);
    assert_eq!(decoded.request_id, permission.request_id);
    assert_eq!(decoded.expires_at_ms, permission.expires_at_ms);
    assert_eq!(decoded.operation, permission.operation);
    assert_eq!(
        task_event_from_legacy(&serde_json::json!({
            "event": "permission_requested",
            "permission": encoded,
        }))
        .unwrap()
        .event
        .and_then(|event| match event {
            TaskEventCase::PermissionRequested(event) => Some(event.permission.epoch),
            _ => None,
        }),
        Some(4)
    );
}
