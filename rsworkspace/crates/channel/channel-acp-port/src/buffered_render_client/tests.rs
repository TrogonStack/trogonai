use super::*;
use agent_client_protocol::v1::schema::{ContentChunk, TextContent, ToolCallUpdateFields};

#[test]
fn a_defaulted_client_has_no_buffered_text_for_any_session() {
    let client = BufferedRenderClient::default();
    assert_eq!(client.take_buffer("any-session"), None);
}

/// A chat channel has no interactive permission surface, so the handler must
/// refuse rather than silently grant, regardless of what the agent asked for.
#[tokio::test]
async fn request_permission_is_always_cancelled() {
    let client = BufferedRenderClient::new();
    let tool_call = ToolCallUpdate::new("call-1", ToolCallUpdateFields::new());
    let request = RequestPermissionRequest::new("session-1", tool_call, Vec::new());

    let response = client
        .request_permission(request)
        .await
        .expect("request_permission does not fail");

    assert_eq!(response.outcome, RequestPermissionOutcome::Cancelled);
}

/// `ClientHandler` requires `Sync`, so the buffers use a `Mutex`; one session's
/// handler panicking while holding the lock must not poison rendering for every
/// other session. Poison the lock for real (rather than asserting on the
/// recovery closure directly) so this fails if the recovery is ever removed.
#[tokio::test]
async fn a_poisoned_lock_does_not_stop_text_from_accumulating() {
    let client = BufferedRenderClient::new();

    let panicked = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let _guard = client.buffers.lock().unwrap();
                panic!("poison the buffers lock");
            })
            .join()
    });
    assert!(panicked.is_err(), "the spawned thread should have panicked");

    let session_id = "poisoned-session";
    let chunk =
        |text: &str| SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(text))));

    client
        .session_notification(SessionNotification::new(session_id, chunk("hello ")))
        .await
        .expect("session_notification recovers from the poisoned lock");
    client
        .session_notification(SessionNotification::new(session_id, chunk("world")))
        .await
        .expect("session_notification recovers from the poisoned lock");

    assert_eq!(client.take_buffer(session_id), Some("hello world".to_string()));
    assert_eq!(client.take_buffer(session_id), None);

    client
        .session_notification(SessionNotification::new(session_id, chunk("leftover")))
        .await
        .expect("session_notification recovers from the poisoned lock");
    client.discard(session_id);
    assert_eq!(client.take_buffer(session_id), None);
}

async fn send(client: &BufferedRenderClient, update: SessionUpdate) {
    client
        .session_notification(SessionNotification::new("s", update))
        .await
        .expect("accepted");
}

async fn say(client: &BufferedRenderClient, text: &str) {
    send(
        client,
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(text)))),
    )
    .await;
}

async fn start(client: &BufferedRenderClient, id: &'static str, title: &str) {
    send(client, SessionUpdate::ToolCall(ToolCall::new(id, title))).await;
}

async fn update(client: &BufferedRenderClient, id: &'static str, fields: ToolCallUpdateFields) {
    send(client, SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(id, fields))).await;
}

async fn finish(client: &BufferedRenderClient, id: &'static str, status: ToolCallStatus) {
    update(client, id, ToolCallUpdateFields::new().status(status)).await;
}

async fn retitle(client: &BufferedRenderClient, id: &'static str, title: &str) {
    update(client, id, ToolCallUpdateFields::new().title(title)).await;
}

fn progress(text: &str, status: Option<&str>) -> Option<Progress> {
    Some(Progress {
        text: text.to_string(),
        status: status.map(str::to_string),
    })
}

/// While a tool runs, the turn says so beside any text written so far; once it
/// finishes the status goes, and the finished reply is the text alone.
#[tokio::test]
async fn a_running_tool_is_reported_beside_the_text_and_gone_from_the_reply() {
    let client = BufferedRenderClient::new();
    start(&client, "t1", "Read src/main.rs").await;
    assert_eq!(client.snapshot("s"), progress("", Some("Working: Read src/main.rs…")));

    say(&client, "Looking at it.").await;
    assert_eq!(
        client.snapshot("s"),
        progress("Looking at it.", Some("Working: Read src/main.rs…"))
    );

    finish(&client, "t1", ToolCallStatus::Completed).await;
    assert_eq!(client.snapshot("s"), progress("Looking at it.", None));
    assert_eq!(client.take_buffer("s").as_deref(), Some("Looking at it."));
}

/// A retitled tool shows its new title, and of several the latest is shown;
/// a failed one stops being shown like a finished one.
#[tokio::test]
async fn the_latest_running_tool_is_shown_with_its_latest_title() {
    let client = BufferedRenderClient::new();
    start(&client, "t1", "Search").await;
    start(&client, "t2", "Run tests").await;
    retitle(&client, "t2", "Run unit tests").await;
    assert_eq!(client.snapshot("s"), progress("", Some("Working: Run unit tests…")));

    finish(&client, "t2", ToolCallStatus::Failed).await;
    assert_eq!(client.snapshot("s"), progress("", Some("Working: Search…")));
}

/// A turn that acted only through tools still answers, and says so if one
/// failed rather than claiming it is done; a turn that did nothing has nothing
/// to say.
#[tokio::test]
async fn a_turn_that_only_used_tools_answers_and_does_not_claim_success_after_a_failure() {
    let client = BufferedRenderClient::new();
    start(&client, "t1", "Write file").await;
    finish(&client, "t1", ToolCallStatus::Completed).await;
    assert_eq!(client.take_buffer("s").as_deref(), Some(crate::TOOLS_ONLY_REPLY));
    assert_eq!(client.take_buffer("s"), None, "taken");

    start(&client, "t2", "Deploy").await;
    finish(&client, "t2", ToolCallStatus::Failed).await;
    assert_eq!(client.take_buffer("s").as_deref(), Some(crate::TOOLS_FAILED_REPLY));

    let created_done = ToolCall::new("t3", "Quick").status(ToolCallStatus::Completed);
    send(&client, SessionUpdate::ToolCall(created_done)).await;
    assert_eq!(
        client.snapshot("s"),
        None,
        "a tool reported already done is never shown running"
    );
}

/// An update about a tool whose turn was already taken (a late "completed")
/// leaves nothing behind, so the next turn cannot inherit it.
#[tokio::test]
async fn a_late_tool_update_leaves_no_state_for_the_next_turn() {
    let client = BufferedRenderClient::new();
    finish(&client, "gone", ToolCallStatus::Completed).await;
    assert_eq!(client.take_buffer("s"), None);
}

/// A finished tool stays finished, whatever is said of it afterwards: a new
/// title, a status that would reopen it, or being announced again.
#[tokio::test]
async fn a_finished_tool_is_not_shown_running_again() {
    let client = BufferedRenderClient::new();
    start(&client, "t1", "Search").await;
    finish(&client, "t1", ToolCallStatus::Completed).await;

    retitle(&client, "t1", "Searched 3 files").await;
    assert_eq!(client.snapshot("s"), None, "retitled");
    finish(&client, "t1", ToolCallStatus::InProgress).await;
    assert_eq!(client.snapshot("s"), None, "reopened");
    start(&client, "t1", "Search").await;
    assert_eq!(client.snapshot("s"), None, "announced again");

    assert_eq!(client.take_buffer("s").as_deref(), Some(crate::TOOLS_ONLY_REPLY));
}

/// A tool announced twice is one tool, so finishing it once ends it.
#[tokio::test]
async fn a_tool_announced_twice_is_shown_once_with_its_latest_title() {
    let client = BufferedRenderClient::new();
    start(&client, "t1", "Search").await;
    start(&client, "t1", "Search again").await;
    assert_eq!(client.snapshot("s"), progress("", Some("Working: Search again…")));

    finish(&client, "t1", ToolCallStatus::Completed).await;
    assert_eq!(client.snapshot("s"), None);
}

/// The agent's last word on whether a call failed is the one the reply
/// repeats.
#[tokio::test]
async fn a_call_finished_twice_is_answered_by_its_last_status() {
    let client = BufferedRenderClient::new();
    start(&client, "t1", "Deploy").await;
    finish(&client, "t1", ToolCallStatus::Completed).await;
    finish(&client, "t1", ToolCallStatus::Failed).await;
    assert_eq!(client.take_buffer("s").as_deref(), Some(crate::TOOLS_FAILED_REPLY));
}

/// Updates about an earlier turn's tool, arriving once the next turn is under
/// way, change nothing in it: not its status, and not what it answers.
#[tokio::test]
async fn a_late_tool_update_does_not_touch_the_turn_under_way() {
    let client = BufferedRenderClient::new();
    start(&client, "old", "Deploy").await;
    client.discard("s");

    start(&client, "new", "Search").await;
    retitle(&client, "old", "Deploying").await;
    assert_eq!(client.snapshot("s"), progress("", Some("Working: Search…")));

    finish(&client, "new", ToolCallStatus::Completed).await;
    finish(&client, "old", ToolCallStatus::Failed).await;
    assert_eq!(client.snapshot("s"), None);
    assert_eq!(client.take_buffer("s").as_deref(), Some(crate::TOOLS_ONLY_REPLY));
}

/// A tool call reported after its turn was taken is not the next turn's: not
/// shown running, and not answered for.
#[tokio::test]
async fn a_late_tool_call_is_dropped_when_the_next_turn_begins() {
    let client = BufferedRenderClient::new();
    start(&client, "running", "Deploy").await;
    start(&client, "failed", "Deploy").await;
    finish(&client, "failed", ToolCallStatus::Failed).await;

    client.begin_turn("s");
    assert_eq!(client.snapshot("s"), None);
    assert_eq!(client.take_buffer("s"), None);
}

/// A tool title comes from the agent and may be a whole command; it is shown
/// as its first line, cut short.
#[tokio::test]
async fn a_long_or_multiline_title_is_shown_as_one_short_line() {
    let client = BufferedRenderClient::new();
    let long = format!("cat <<EOF\n{}\nEOF", "x".repeat(10));
    send(&client, SessionUpdate::ToolCall(ToolCall::new("t1", long))).await;
    assert_eq!(client.snapshot("s"), progress("", Some("Working: cat <<EOF…")));

    send(&client, SessionUpdate::ToolCall(ToolCall::new("t2", "y".repeat(200)))).await;
    let status = client
        .snapshot("s")
        .and_then(|progress| progress.status)
        .expect("status");
    assert_eq!(
        status.chars().count(),
        "Working: ".len() + 80 + 2,
        "cut at 80 and marked"
    );
}
