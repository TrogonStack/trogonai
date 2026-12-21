use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use testcontainers_modules::testcontainers::bollard::API_DEFAULT_VERSION;
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpListener;

use super::*;

const LIFELINE_ID: &str = "693ea35f1e4e";
const TIED_ID: &str = "6f4c2e25425c";

/// What rootless Podman 4.9.3 answered for a lifeline whose test process was killed, once Podman had gone through
/// its handling of a reboot.
fn reset_by_a_reboot() -> Value {
    json!({
        "Status": "created", "Running": false, "Paused": false, "Restarting": false, "OOMKilled": false,
        "Dead": false, "Pid": 0, "ExitCode": 0, "Error": "", "StartedAt": "2026-12-20T16:26:58.94265656Z",
        "FinishedAt": "0001-01-01T00:00:00Z", "Health": {"Status": "", "FailingStreak": 0, "Log": null}
    })
}

/// The same engine's answer for a container that was created and not started.
fn about_to_start() -> Value {
    let mut state = reset_by_a_reboot();
    state["StartedAt"] = json!("0001-01-01T00:00:00Z");
    state
}

/// An engine with one lifeline and one container in its PID namespace. Like Podman, it refuses to prune the lifeline
/// while that container is there.
struct Engine {
    lifeline: Value,
    older_than_the_prune_age: bool,
    another_prune_runs: bool,
    containers: Vec<&'static str>,
}

impl Engine {
    fn reply(&mut self, method: &str, target: &str) -> (u16, Value) {
        let lifeline = format!("/containers/{LIFELINE_ID}/json");
        let tied = format!("/containers/{TIED_ID}");
        let path = target.split('?').next().unwrap_or(target);
        match method {
            "GET" if path.ends_with("/containers/json") => {
                let listed = target.contains("exited") && self.containers.contains(&TIED_ID);
                let tied = json!({"Id": TIED_ID, "Labels": {TEST_LIFELINE_LABEL: LIFELINE_ID}});
                (200, if listed { json!([tied]) } else { json!([]) })
            }
            "GET" if path.ends_with(&lifeline) => (200, json!({"Id": LIFELINE_ID, "State": self.lifeline})),
            "POST" if path.ends_with(&format!("{tied}/kill")) => (409, json!({"message": "not running"})),
            "DELETE" if path.ends_with(&tied) => {
                self.containers.retain(|id| *id != TIED_ID);
                (204, Value::Null)
            }
            "POST" if path.ends_with("/containers/prune") => {
                if self.another_prune_runs {
                    return (409, json!({"message": "a prune operation is already running"}));
                }
                let spared = target.contains("until") && !self.older_than_the_prune_age;
                if !spared && self.containers.contains(&TIED_ID) {
                    let message = format!("container {LIFELINE_ID} has dependent containers: {TIED_ID}");
                    return (500, json!({"message": message}));
                }
                if !spared {
                    self.containers.retain(|id| *id != LIFELINE_ID);
                }
                (200, json!({"ContainersDeleted": [], "SpaceReclaimed": 0}))
            }
            _ => panic!("unexpected request: {method} {target}"),
        }
    }
}

/// Runs one reclaim against an engine whose lifeline is in `state`, and says which containers are left.
async fn left_by_a_reclaim(
    state: Value,
    older_than_the_prune_age: bool,
) -> (Result<(), DockerError>, Vec<&'static str>) {
    left_by_a_reclaim_from(Engine {
        lifeline: state,
        older_than_the_prune_age,
        another_prune_runs: false,
        containers: vec![LIFELINE_ID, TIED_ID],
    })
    .await
}

async fn left_by_a_reclaim_from(engine: Engine) -> (Result<(), DockerError>, Vec<&'static str>) {
    let engine = Arc::new(Mutex::new(engine));
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let served = engine.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut connection, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(connection.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap();
            let mut words = request.split_ascii_whitespace();
            let (method, target) = (words.next().unwrap(), words.next().unwrap());
            let (status, body) = served.lock().unwrap().reply(method, target);
            let body = if status == 204 { String::new() } else { body.to_string() };
            let reply = format!(
                "HTTP/1.1 {status} -\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            connection.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    let docker = Docker::connect_with_http(&format!("tcp://{address}"), 10, API_DEFAULT_VERSION).unwrap();
    let outcome = reclaim_from(&docker).await;
    assert!(!server.is_finished(), "the engine met a request it does not know");
    server.abort();
    let left = engine.lock().unwrap().containers.clone();
    (outcome, left)
}

#[tokio::test]
async fn a_lifeline_a_reboot_reset_to_created_goes_after_the_containers_tied_to_it() {
    let (outcome, left) = left_by_a_reclaim(reset_by_a_reboot(), true).await;
    assert!(left.is_empty(), "left behind: {left:?} ({outcome:?})");
    outcome.expect("reclaim");
}

#[tokio::test]
async fn a_lifeline_that_is_about_to_start_is_kept_with_the_containers_tied_to_it() {
    let (outcome, left) = left_by_a_reclaim(about_to_start(), false).await;
    outcome.expect("reclaim");
    assert_eq!(left, [LIFELINE_ID, TIED_ID]);
}

#[tokio::test]
async fn a_reclaim_leaves_the_lifelines_to_the_next_one_while_another_prune_runs() {
    let (outcome, left) = left_by_a_reclaim_from(Engine {
        lifeline: reset_by_a_reboot(),
        older_than_the_prune_age: true,
        another_prune_runs: true,
        containers: vec![LIFELINE_ID, TIED_ID],
    })
    .await;
    outcome.expect("reclaim");
    assert_eq!(left, [LIFELINE_ID]);
}
