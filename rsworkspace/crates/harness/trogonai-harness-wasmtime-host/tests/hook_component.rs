//! Lifecycle hooks through real `status-hook` components.
//!
//! These need `target/components/trogonai-herdr-hook.wasm` (`mise run
//! component-herdr-hook`) and `trogonai-http-tool.wasm` (`mise run
//! component-http-tool`). They are ignored by default for that reason; run
//! them with `--ignored` after building those.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use trogonai_harness_contracts::hook::{
    AttentionKind, AttentionRequiredHandler, AttentionRequiredInput, Invocation, PostTurnEndHandler, PostTurnEndInput,
    Scope, SessionEndHandler, SessionEndInput, SessionStartHandler, SessionStartInput, TurnStartHandler,
    TurnStartInput,
};
use trogonai_harness_host::{LineSocket, LineSocketError};
use trogonai_harness_host_native::{HookComponent, MultiplexerGrant};
use trogonai_harness_types::{SessionId, TurnId, TurnPresentationOutcome};

fn artifact(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../target/components")
        .join(name)
}

/// Records every line, and where and how long it was sent for.
#[derive(Default)]
struct Recorded {
    sent: Mutex<Vec<(PathBuf, String, Duration)>>,
    refuse: bool,
}

#[async_trait]
impl LineSocket for Recorded {
    async fn exchange(&self, path: &Path, line: &str, reply_budget: Duration) -> Result<(), LineSocketError> {
        if self.refuse {
            return Err(LineSocketError::NotConnected(path.display().to_string()));
        }
        self.sent
            .lock()
            .unwrap()
            .push((path.to_owned(), line.to_owned(), reply_budget));
        Ok(())
    }
}

impl Recorded {
    /// The method of each line sent, with the state when it is a report.
    fn methods(&self) -> Vec<String> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .map(|(_, line, _)| {
                let value: Value = serde_json::from_str(line).unwrap();
                let method = value["method"].as_str().unwrap().to_owned();
                match value["params"]["state"].as_str() {
                    Some(state) => format!("{method} {state}"),
                    None => method,
                }
            })
            .collect()
    }
}

fn load(name: &str, socket: &Arc<Recorded>) -> HookComponent {
    let grant = MultiplexerGrant::new(
        PathBuf::from("/run/herdr.sock"),
        "w1:p1".to_owned(),
        Arc::clone(socket) as Arc<dyn LineSocket>,
        Duration::from_millis(250),
    );
    HookComponent::from_file(&artifact(name), Some(grant)).expect("the component was built")
}

fn session() -> Scope {
    Scope::interactive("/workspace").in_session(SessionId::new("r-sessionX").unwrap())
}

fn turn() -> Invocation {
    Invocation::new(session()).in_turn(TurnId::new(1))
}

fn run_a_whole_session(component: &HookComponent) {
    block_on(async {
        SessionStartHandler::run(
            component,
            SessionStartInput {
                invocation: Invocation::new(session()),
                resumable: true,
            },
        )
        .await
        .unwrap();
        TurnStartHandler::run(component, TurnStartInput { invocation: turn() })
            .await
            .unwrap();
        AttentionRequiredHandler::run(
            component,
            AttentionRequiredInput {
                invocation: turn(),
                kind: AttentionKind::Permission,
            },
        )
        .await
        .unwrap();
        PostTurnEndHandler::run(
            component,
            PostTurnEndInput {
                invocation: turn(),
                outcome: TurnPresentationOutcome::Completed,
                provider_disposition: None,
            },
        )
        .await
        .unwrap();
        SessionEndHandler::run(
            component,
            SessionEndInput {
                invocation: Invocation::new(session()),
            },
        )
        .await
        .unwrap();
    });
}

#[test]
#[ignore = "needs target/components/trogonai-herdr-hook.wasm"]
fn the_herdr_hook_reports_a_whole_session_to_the_granted_pane_in_order() {
    let socket = Arc::new(Recorded::default());
    let component = load("trogonai-herdr-hook.wasm", &socket);
    run_a_whole_session(&component);
    component.shutdown();

    assert_eq!(
        socket.methods(),
        [
            "pane.report_agent idle",
            "pane.rename",
            "agent.rename",
            "pane.report_agent_session",
            "pane.report_agent working",
            "pane.report_agent blocked",
            "pane.report_agent idle",
            "agent.rename",
            "pane.clear_agent_authority",
            "pane.rename",
        ]
    );
    let sent = socket.sent.lock().unwrap();
    for (path, line, budget) in sent.iter() {
        assert_eq!(path, Path::new("/run/herdr.sock"));
        assert_eq!(*budget, Duration::from_millis(250));
        assert!(line.contains("w1:p1"), "{line}");
    }
    let session: Value = serde_json::from_str(&sent[3].1).unwrap();
    assert_eq!(
        session["params"]["resume_argv"],
        serde_json::json!(["trogonai", "--resume", "r-sessionX"])
    );
}

#[test]
#[ignore = "needs target/components/trogonai-herdr-hook.wasm"]
fn a_herdr_that_is_not_listening_never_fails_a_hook() {
    let socket = Arc::new(Recorded {
        refuse: true,
        ..Recorded::default()
    });
    let component = load("trogonai-herdr-hook.wasm", &socket);
    run_a_whole_session(&component);
    component.shutdown();
    assert!(socket.methods().is_empty());
}

#[test]
#[ignore = "needs target/components/trogonai-herdr-hook.wasm"]
fn without_a_grant_the_hook_runs_and_reaches_nothing() {
    let component =
        HookComponent::from_file(&artifact("trogonai-herdr-hook.wasm"), None).expect("the component was built");
    run_a_whole_session(&component);
    component.shutdown();
}

#[test]
#[ignore = "needs target/components/trogonai-herdr-hook.wasm"]
fn events_from_two_threads_reach_the_component_one_at_a_time() {
    let socket = Arc::new(Recorded::default());
    let component = load("trogonai-herdr-hook.wasm", &socket);
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let component = component.clone();
            std::thread::spawn(move || {
                for _ in 0..10 {
                    block_on(TurnStartHandler::run(&component, TurnStartInput { invocation: turn() })).unwrap();
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    component.shutdown();
    let sent = socket.sent.lock().unwrap();
    assert_eq!(sent.len(), 20);
    let mut ids: Vec<u64> = sent
        .iter()
        .map(|(_, line, _)| {
            let value: Value = serde_json::from_str(line).unwrap();
            value["id"].as_str().unwrap().parse().unwrap()
        })
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 20, "a request id was reused");
}

#[test]
#[ignore = "needs target/components/trogonai-http-tool.wasm"]
fn a_component_that_imports_more_than_the_hook_world_never_runs() {
    let socket = Arc::new(Recorded::default());
    let component = load("trogonai-http-tool.wasm", &socket);
    run_a_whole_session(&component);
    component.shutdown();
    assert!(socket.methods().is_empty());
}

#[test]
#[ignore = "needs target/components/trogonai-herdr-hook.wasm"]
fn terminal_retirement_discards_late_events_from_cloned_handles() {
    let socket = Arc::new(Recorded::default());
    let component = load("trogonai-herdr-hook.wasm", &socket);
    let detached_worker = component.clone();
    component.retire_after_session_end();
    run_a_whole_session(&component);
    let released = socket.methods();
    assert_eq!(
        &released[released.len() - 3..],
        ["agent.rename", "pane.clear_agent_authority", "pane.rename"]
    );

    block_on(async {
        PostTurnEndHandler::run(
            &detached_worker,
            PostTurnEndInput {
                invocation: turn(),
                outcome: TurnPresentationOutcome::Interrupted,
                provider_disposition: None,
            },
        )
        .await
        .unwrap();
        SessionStartHandler::run(
            &detached_worker,
            SessionStartInput {
                invocation: Invocation::new(session()),
                resumable: true,
            },
        )
        .await
        .unwrap();
    });
    component.shutdown();
    assert_eq!(
        socket.methods(),
        released,
        "TERMINAL_RETIREMENT_MUST_KEEP_RELEASE_FINAL"
    );
}

#[test]
#[ignore = "needs target/components/trogonai-herdr-hook.wasm"]
fn ordinary_session_end_allows_the_same_session_to_start_again() {
    let socket = Arc::new(Recorded::default());
    let component = load("trogonai-herdr-hook.wasm", &socket);
    run_a_whole_session(&component);
    let first = socket.methods();
    assert_eq!(
        first,
        [
            "pane.report_agent idle",
            "pane.rename",
            "agent.rename",
            "pane.report_agent_session",
            "pane.report_agent working",
            "pane.report_agent blocked",
            "pane.report_agent idle",
            "agent.rename",
            "pane.clear_agent_authority",
            "pane.rename",
        ]
    );
    run_a_whole_session(&component);
    component.shutdown();
    let mut expected = first.clone();
    expected.extend(first);
    assert_eq!(socket.methods(), expected);
}

struct ReleaseGate {
    recorded: Recorded,
    entered: std::sync::mpsc::Sender<()>,
    resume: Mutex<std::sync::mpsc::Receiver<()>>,
}

#[async_trait]
impl LineSocket for ReleaseGate {
    async fn exchange(&self, path: &Path, line: &str, reply_budget: Duration) -> Result<(), LineSocketError> {
        let method: Value = serde_json::from_str(line).unwrap();
        self.recorded.exchange(path, line, reply_budget).await?;
        if method["method"] == "pane.clear_agent_authority" {
            self.entered.send(()).unwrap();
            self.resume
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2))
                .expect("the test releases the final callback");
        }
        Ok(())
    }
}

#[test]
#[ignore = "needs target/components/trogonai-herdr-hook.wasm"]
fn terminal_retirement_settles_events_waiting_behind_the_release_callback() {
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let socket = Arc::new(ReleaseGate {
        recorded: Recorded::default(),
        entered: entered_tx,
        resume: Mutex::new(resume_rx),
    });
    let component = HookComponent::from_file(
        &artifact("trogonai-herdr-hook.wasm"),
        Some(MultiplexerGrant::new(
            PathBuf::from("/run/herdr.sock"),
            "w1:p1".to_owned(),
            Arc::clone(&socket) as Arc<dyn LineSocket>,
            Duration::from_millis(250),
        )),
    )
    .expect("the component was built");
    block_on(SessionStartHandler::run(
        &component,
        SessionStartInput {
            invocation: Invocation::new(session()),
            resumable: true,
        },
    ))
    .unwrap();
    block_on(TurnStartHandler::run(&component, TurnStartInput { invocation: turn() })).unwrap();
    component.retire_after_session_end();

    let ending = component.clone();
    let (ended_tx, ended_rx) = std::sync::mpsc::channel();
    let ending_thread = std::thread::spawn(move || {
        let result = block_on(SessionEndHandler::run(
            &ending,
            SessionEndInput {
                invocation: Invocation::new(session()),
            },
        ));
        let _ = ended_tx.send(result);
    });
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the final release callback is in progress");
    let detached_worker = component.clone();
    let mut late: Pin<Box<dyn Future<Output = _> + Send>> = Box::pin(async move {
        PostTurnEndHandler::run(
            &detached_worker,
            PostTurnEndInput {
                invocation: turn(),
                outcome: TurnPresentationOutcome::Interrupted,
                provider_disposition: None,
            },
        )
        .await
    });
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    let first_poll = late.as_mut().poll(&mut context);
    resume_tx.send(()).unwrap();
    ended_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the release callback finishes")
        .unwrap();
    ending_thread.join().unwrap();

    match first_poll {
        Poll::Ready(result) => result.unwrap(),
        Poll::Pending => {
            let (settled_tx, settled_rx) = std::sync::mpsc::channel();
            let waiter = std::thread::spawn(move || {
                let result = block_on(late);
                let _ = settled_tx.send(result);
            });
            settled_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("retirement settles a waiting late caller")
                .unwrap();
            waiter.join().unwrap();
        }
    }
    component.shutdown();
    assert_eq!(
        socket.recorded.methods(),
        [
            "pane.report_agent idle",
            "pane.rename",
            "agent.rename",
            "pane.report_agent_session",
            "pane.report_agent working",
            "agent.rename",
            "pane.clear_agent_authority",
            "pane.rename",
        ],
        "TERMINAL_RETIREMENT_MUST_DROP_WAITING_LATE_EVENTS"
    );
}
