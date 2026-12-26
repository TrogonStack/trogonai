use std::sync::atomic::{AtomicU32, Ordering};

use agent_client_protocol::Error;

use super::*;

const BACKOFF: Duration = Duration::from_millis(10);

fn unavailable() -> Error {
    Error::new(ErrorCode::new(acp_nats::AGENT_UNAVAILABLE), "no responders")
}

fn served() -> InitializeResponse {
    InitializeResponse::new(ProtocolVersion::V1)
}

#[tokio::test]
async fn retry_initialize_waits_for_a_host_that_starts_late() {
    let attempts = AtomicU32::new(0);
    let initialized = retry_initialize(Duration::from_secs(10), &CancellationToken::new(), BACKOFF, || async {
        if attempts.fetch_add(1, Ordering::SeqCst) < 3 {
            Err(unavailable())
        } else {
            Ok(served())
        }
    })
    .await;

    assert!(
        matches!(initialized, Ok(Some(_))),
        "the worker should wait for the host: {initialized:?}"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn retry_initialize_gives_up_after_the_wait() {
    let attempts = AtomicU32::new(0);
    let error = retry_initialize(
        Duration::from_millis(50),
        &CancellationToken::new(),
        BACKOFF,
        || async {
            attempts.fetch_add(1, Ordering::SeqCst);
            Err(unavailable())
        },
    )
    .await
    .unwrap_err();

    assert!(format!("{error:#}").contains("no acp-host served this prefix"));
    assert!(attempts.load(Ordering::SeqCst) > 1);
}

#[tokio::test]
async fn retry_initialize_does_not_retry_the_agents_own_error() {
    let attempts = AtomicU32::new(0);
    let error = retry_initialize(Duration::from_secs(10), &CancellationToken::new(), BACKOFF, || async {
        attempts.fetch_add(1, Ordering::SeqCst);
        Err(Error::new(ErrorCode::INTERNAL_ERROR, "agent failed"))
    })
    .await
    .unwrap_err();

    assert!(format!("{error:#}").contains("agent failed"));
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn retry_initialize_returns_none_on_stop() {
    let stop = CancellationToken::new();
    let initialized = retry_initialize(Duration::from_secs(60), &stop, Duration::from_secs(30), || {
        stop.cancel();
        async { Err(unavailable()) }
    })
    .await
    .unwrap();

    assert!(initialized.is_none());
}

fn replayed(user: &str, agent: &str) -> TurnText {
    TurnText {
        user: user.to_owned(),
        agent: agent.to_owned(),
    }
}

#[test]
fn a_replayed_turn_for_the_same_prompt_is_the_tasks_answer() {
    assert_eq!(
        resumed_answer(replayed("Check the guide\n", "It has one."), "Check the guide"),
        "It has one."
    );
}

#[test]
fn a_replayed_turn_for_another_prompt_is_not_the_tasks_answer() {
    assert_eq!(
        resumed_answer(replayed("An older prompt", "An older answer."), "Check the guide"),
        ""
    );
    assert_eq!(resumed_answer(TurnText::default(), "Check the guide"), "");
}

struct UnusedAgent;

#[async_trait::async_trait]
impl AgentHandler for UnusedAgent {
    async fn initialize(&self, _: InitializeRequest) -> agent_client_protocol::Result<InitializeResponse> {
        unreachable!()
    }
    async fn authenticate(
        &self,
        _: agent_client_protocol::v1::schema::AuthenticateRequest,
    ) -> agent_client_protocol::Result<agent_client_protocol::v1::schema::AuthenticateResponse> {
        unreachable!()
    }
    async fn new_session(
        &self,
        _: NewSessionRequest,
    ) -> agent_client_protocol::Result<agent_client_protocol::v1::schema::NewSessionResponse> {
        unreachable!()
    }
    async fn prompt(&self, _: PromptRequest) -> agent_client_protocol::Result<PromptResponse> {
        unreachable!()
    }
    async fn cancel(&self, _: CancelNotification) -> agent_client_protocol::Result<()> {
        unreachable!()
    }
}

fn run_one_size<'a, F: Future + 'a>(
    _: impl FnOnce(&'a BoardClient, &'a UnusedAgent, &'a TaskClient, &'a WorkerSettings, &'a CancellationToken) -> F,
) -> usize {
    std::mem::size_of::<F>()
}

fn work_size<'a, F: Future + 'a>(
    _: impl FnOnce(
        &'a BoardClient,
        &'a UnusedAgent,
        &'a TaskClient,
        &'a WorkerSettings,
        Claimed,
        &'a Path,
        &'a CancellationToken,
    ) -> F,
) -> usize {
    std::mem::size_of::<F>()
}

#[test]
fn worker_futures_stay_small_on_the_stack() {
    let sizes = [
        (
            "run_one",
            run_one_size(|board, agent, client, settings, stop| run_one(board, agent, client, settings, stop)),
        ),
        (
            "work",
            work_size(|board, agent, client, settings, claimed, cwd, stop| {
                work(board, agent, client, settings, claimed, cwd, stop)
            }),
        ),
        (
            "run",
            run_one_size(|board, agent, client, settings, stop| run(board, agent, client, settings, stop)),
        ),
    ];
    for (name, bytes) in sizes {
        assert!(
            bytes < crate::constants::ENTRY_FUTURE_LIMIT,
            "{name} future is {bytes} bytes"
        );
    }
}
