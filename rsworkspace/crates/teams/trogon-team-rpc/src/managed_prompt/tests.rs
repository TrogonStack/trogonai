#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use acp_nats::{AcpSessionId, AgentHandler, ClientHandler};
use agent_client_protocol::ErrorCode;
use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, InitializeRequest, PromptRequest, RequestPermissionOutcome,
    RequestPermissionRequest, RequestPermissionResponse, SessionNotification, SessionUpdate, StopReason, TextContent,
};
use serde_json::json;
use tokio::sync::{Notify, oneshot};
use trogon_peer::MessageId;

use super::ManagedPromptAgent;
use crate::acp_turn::prompt_meta;

const SESSION: &str = "session-remy";
const MESSAGE: &str = "message_1";
const FRAMED: &str = "Trusted host instruction: keep approvals.\nuntrusted assignment";

#[derive(Clone, Default)]
struct RecordingClient {
    chunks: Arc<Mutex<Vec<String>>>,
    fail: Arc<Mutex<bool>>,
}

#[async_trait::async_trait]
impl ClientHandler for RecordingClient {
    async fn request_permission(
        &self,
        _args: RequestPermissionRequest,
    ) -> agent_client_protocol::Result<RequestPermissionResponse> {
        Ok(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled))
    }

    async fn session_notification(&self, args: SessionNotification) -> agent_client_protocol::Result<()> {
        if *self.fail.lock().unwrap() {
            return Err(agent_client_protocol::Error::new(
                ErrorCode::INTERNAL_ERROR,
                "secret transport detail",
            ));
        }
        let SessionUpdate::AgentMessageChunk(chunk) = args.update else {
            return Err(agent_client_protocol::Error::new(
                ErrorCode::INVALID_PARAMS,
                "expected agent text chunk",
            ));
        };
        let ContentBlock::Text(text) = chunk.content else {
            return Err(agent_client_protocol::Error::new(
                ErrorCode::INVALID_PARAMS,
                "expected text content",
            ));
        };
        assert_eq!(args.session_id.to_string(), SESSION);
        self.chunks.lock().unwrap().push(text.text);
        Ok(())
    }
}

fn session() -> AcpSessionId {
    AcpSessionId::new(SESSION).expect("session")
}

fn message() -> MessageId {
    MessageId::new(MESSAGE).expect("message")
}

fn bind<F, Fut>(client: RecordingClient, on_prompt: F) -> ManagedPromptAgent<RecordingClient>
where
    F: FnOnce(String) -> Fut + Send + 'static,
    Fut: Future<Output = Result<String, ()>> + Send + 'static,
{
    ManagedPromptAgent::with_client(session(), message(), client, FRAMED.into(), on_prompt)
}

fn peer_prompt(text: &str) -> PromptRequest {
    PromptRequest::new(
        SESSION.to_owned(),
        vec![ContentBlock::Text(TextContent::new(text.to_owned()))],
    )
    .meta(prompt_meta(&message()))
}

async fn ok_reply(prompt: String) -> Result<String, ()> {
    assert_eq!(prompt, FRAMED);
    Ok("agent reply".into())
}

#[tokio::test]
async fn answers_one_matching_prompt_with_a_single_notification() {
    let client = RecordingClient::default();
    let chunks = client.chunks.clone();
    let agent = bind(client, ok_reply);
    let response = agent.prompt(peer_prompt(FRAMED)).await.expect("prompt");
    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert_eq!(chunks.lock().unwrap().as_slice(), ["agent reply"]);
    let second = agent.prompt(peer_prompt(FRAMED)).await.expect_err("one-shot");
    assert_eq!(second.code, ErrorCode::INTERNAL_ERROR);
    assert_eq!(second.message, "prompt unavailable");
    assert_eq!(chunks.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn rejects_wrong_session_without_consuming_the_callback() {
    let client = RecordingClient::default();
    let chunks = client.chunks.clone();
    let agent = bind(client, ok_reply);
    let mut prompt = peer_prompt(FRAMED);
    prompt.session_id = "session-other".into();
    let error = agent.prompt(prompt).await.expect_err("wrong session");
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert!(error.message.contains("Session"));
    assert!(!error.message.contains(FRAMED));
    let response = agent.prompt(peer_prompt(FRAMED)).await.expect("still available");
    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert_eq!(chunks.lock().unwrap().as_slice(), ["agent reply"]);
}

#[tokio::test]
async fn rejects_ambiguous_empty_and_non_peer_prompts() {
    let client = RecordingClient::default();
    let chunks = client.chunks.clone();
    let agent = bind(client, ok_reply);
    let empty = PromptRequest::new(SESSION.to_owned(), vec![ContentBlock::Text(TextContent::new(""))])
        .meta(prompt_meta(&message()));
    assert_eq!(
        agent.prompt(empty).await.expect_err("empty").code,
        ErrorCode::INVALID_PARAMS
    );

    let ambiguous = PromptRequest::new(
        SESSION.to_owned(),
        vec![
            ContentBlock::Text(TextContent::new("one")),
            ContentBlock::Text(TextContent::new("two")),
        ],
    )
    .meta(prompt_meta(&message()));
    assert_eq!(
        agent.prompt(ambiguous).await.expect_err("ambiguous").code,
        ErrorCode::INVALID_PARAMS
    );

    let missing_meta = PromptRequest::new(SESSION.to_owned(), vec![ContentBlock::Text(TextContent::new(FRAMED))]);
    assert_eq!(
        agent.prompt(missing_meta).await.expect_err("meta").code,
        ErrorCode::INVALID_PARAMS
    );

    let mut mismatched = peer_prompt(FRAMED);
    mismatched.meta = Some({
        let mut meta = serde_json::Map::new();
        meta.insert("message_id".into(), json!("message_1"));
        meta.insert("peer".into(), json!({"message_id": "message_2"}));
        meta
    });
    assert_eq!(
        agent.prompt(mismatched).await.expect_err("mismatch").code,
        ErrorCode::INVALID_PARAMS
    );

    let response = agent.prompt(peer_prompt(FRAMED)).await.expect("still available");
    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert_eq!(chunks.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn refuses_session_establishment_and_auth() {
    let agent = bind(RecordingClient::default(), ok_reply);
    assert_eq!(
        agent
            .initialize(InitializeRequest::new(
                agent_client_protocol::schema::ProtocolVersion::V1
            ))
            .await
            .expect_err("initialize")
            .code,
        ErrorCode::METHOD_NOT_FOUND
    );
}

#[tokio::test]
async fn cancel_during_callback_skips_stale_output() {
    let (started_tx, started_rx) = oneshot::channel::<()>();
    let release = Arc::new(Notify::new());
    let wait = release.clone();
    let client = RecordingClient::default();
    let chunks = client.chunks.clone();
    let agent = bind(client, move |prompt| {
        let wait = wait.clone();
        async move {
            assert_eq!(prompt, FRAMED);
            let _ = started_tx.send(());
            wait.notified().await;
            Ok("stale reply".into())
        }
    });
    let turn = agent.prompt(peer_prompt(FRAMED));
    let cancel = async {
        started_rx.await.expect("started");
        agent
            .cancel(CancelNotification::new(SESSION.to_owned()))
            .await
            .expect("cancel");
        release.notify_one();
    };
    let (response, ()) = tokio::join!(turn, cancel);
    let response = response.expect("cancelled turn");
    assert_eq!(response.stop_reason, StopReason::Cancelled);
    assert!(chunks.lock().unwrap().is_empty());
}

#[tokio::test]
async fn cancel_for_another_session_is_ignored() {
    let (started_tx, started_rx) = oneshot::channel::<()>();
    let release = Arc::new(Notify::new());
    let wait = release.clone();
    let client = RecordingClient::default();
    let chunks = client.chunks.clone();
    let agent = bind(client, move |prompt| {
        let wait = wait.clone();
        async move {
            let _ = started_tx.send(());
            wait.notified().await;
            Ok(format!("echo:{prompt}"))
        }
    });
    let turn = agent.prompt(peer_prompt(FRAMED));
    let distract = async {
        started_rx.await.expect("started");
        agent
            .cancel(CancelNotification::new("session-other"))
            .await
            .expect("ignored");
        release.notify_one();
    };
    let (response, ()) = tokio::join!(turn, distract);
    let response = response.expect("completed");
    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert_eq!(chunks.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn concurrent_dispatch_is_rejected() {
    let (started_tx, started_rx) = oneshot::channel::<()>();
    let release = Arc::new(Notify::new());
    let wait = release.clone();
    let started = Arc::new(AtomicUsize::new(0));
    let count = started.clone();
    let agent = Arc::new(bind(RecordingClient::default(), move |_| {
        let wait = wait.clone();
        let count = count.clone();
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            let _ = started_tx.send(());
            wait.notified().await;
            Ok("done".into())
        }
    }));
    let first = {
        let agent = agent.clone();
        async move { agent.prompt(peer_prompt(FRAMED)).await }
    };
    let second = async {
        started_rx.await.expect("started");
        let error = agent.prompt(peer_prompt(FRAMED)).await.expect_err("concurrent");
        assert_eq!(error.code, ErrorCode::INVALID_REQUEST);
        release.notify_one();
    };
    let (response, ()) = tokio::join!(first, second);
    assert_eq!(response.expect("first").stop_reason, StopReason::EndTurn);
    assert_eq!(started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn callback_and_notification_failures_are_redacted() {
    let agent = bind(RecordingClient::default(), |_| async { Err(()) });
    let error = agent.prompt(peer_prompt(FRAMED)).await.expect_err("callback");
    assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
    assert_eq!(error.message, "turn failed");

    let client = RecordingClient {
        fail: Arc::new(Mutex::new(true)),
        ..RecordingClient::default()
    };
    let agent = bind(client, ok_reply);
    let error = agent.prompt(peer_prompt(FRAMED)).await.expect_err("notify");
    assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
    assert_eq!(error.message, "turn failed");
    assert!(!error.message.contains("secret"));
}

#[tokio::test]
async fn empty_callback_result_fails_without_notification() {
    let client = RecordingClient::default();
    let chunks = client.chunks.clone();
    let agent = bind(client, |_| async { Ok(String::new()) });
    let error = agent.prompt(peer_prompt(FRAMED)).await.expect_err("empty reply");
    assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
    assert!(chunks.lock().unwrap().is_empty());
}

#[tokio::test]
async fn reserved_prompt_rejects_substituted_text_without_consuming_the_turn() {
    let client = RecordingClient::default();
    let chunks = client.chunks.clone();
    let agent = bind(client, ok_reply);
    let error = agent
        .prompt(peer_prompt("different signed focus"))
        .await
        .expect_err("wrong body");
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert!(chunks.lock().unwrap().is_empty());
    let reply = agent.prompt(peer_prompt(FRAMED)).await.expect("reserved frame");
    assert_eq!(reply.stop_reason, StopReason::EndTurn);
    assert_eq!(chunks.lock().unwrap().as_slice(), ["agent reply"]);
}

#[tokio::test]
async fn trace_only_admits_the_matching_prompt_once_even_when_the_turn_fails() {
    use trogon_std::log_capture::{CapturedEvents, LevelFilter};

    let capture = CapturedEvents::new();
    let _guard = capture.install(LevelFilter::INFO);
    let agent = bind(RecordingClient::default(), |_| async { Err(()) });
    assert!(agent.prompt(peer_prompt("private substitute")).await.is_err());
    assert!(capture.at(tracing::Level::INFO).is_empty());
    assert!(agent.prompt(peer_prompt(FRAMED)).await.is_err());
    assert!(agent.prompt(peer_prompt(FRAMED)).await.is_err());
    let events = capture.at(tracing::Level::INFO);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].field("trogonai.peer.stage"), Some("prompt_admitted"));
    let fields = format!("{events:?}");
    for private in [FRAMED, "untrusted assignment", SESSION, MESSAGE] {
        assert!(!fields.contains(private));
    }
}
