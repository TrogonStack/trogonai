use agent_client_protocol::v1::schema::{SessionStatus, SessionStatusResponse};
use board_client::live_probe::ProbeRequest;
use board_client::trogonai::board::v1alpha1::TaskLiveRun;

use super::{ProbeIdentity, accept, instance, is_open, reply};

fn identity() -> ProbeIdentity {
    ProbeIdentity {
        board: "board-1".into(),
        task: "task-1".into(),
        epoch: 4,
        holder: "worker-1".into(),
        session: "session-1".into(),
    }
}

fn probe(board: &str, task: &str, nonce: &str) -> Vec<u8> {
    serde_json::to_vec(&ProbeRequest {
        nonce: nonce.into(),
        board: board.into(),
        task: task.into(),
    })
    .unwrap()
}

#[test]
fn only_a_probe_for_this_run_with_a_nonce_is_accepted() {
    assert!(accept(&identity(), &probe("board-1", "task-1", "n1")).is_some());
    assert!(accept(&identity(), &probe("board-2", "task-1", "n1")).is_none());
    assert!(accept(&identity(), &probe("board-1", "task-2", "n1")).is_none());
    assert!(accept(&identity(), &probe("board-1", "task-1", "")).is_none());
    assert!(accept(&identity(), b"not json").is_none());
}

#[test]
fn only_an_open_session_status_answers_the_probe() {
    let status = |status| Ok(SessionStatusResponse::new(status));
    assert!(is_open(Some(&status(SessionStatus::Open))));
    assert!(!is_open(Some(&status(SessionStatus::Saved))));
    assert!(!is_open(Some(&status(SessionStatus::Other("paused".into())))));
    assert!(!is_open(Some(&Err(agent_client_protocol::Error::method_not_found()))));
    // No status before the timeout.
    assert!(!is_open(None));
}

#[test]
fn a_reply_reports_the_claim_session_and_latest_snapshot() {
    let request = accept(&identity(), &probe("board-1", "task-1", "n1")).unwrap();
    let run = TaskLiveRun {
        machine: "runner-a".into(),
        agent: "acp-agent".into(),
        terminal: "sandbox-terminal:lease-1:shell".into(),
        ..Default::default()
    };
    let reply = reply(&identity(), request, &run);
    assert_eq!(
        serde_json::to_value(&reply).unwrap(),
        serde_json::json!({
            "nonce": "n1",
            "board": "board-1",
            "task": "task-1",
            "epoch": 4,
            "holder": "worker-1",
            "session": "session-1",
            "machine": "runner-a",
            "agent": "acp-agent",
            "terminal": "sandbox-terminal:lease-1:shell",
            "instance": instance(),
        })
    );
}
