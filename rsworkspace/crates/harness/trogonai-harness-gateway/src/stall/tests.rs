use std::task::Poll;

use futures_executor::block_on;
use futures_util::stream;
use trogonai_harness_contracts::provider::{
    Delivery, NetworkFailureCause, ProviderError, ProviderRequest, RequestOptions, StreamEvent, StreamProvider,
    ToolChoice, VerifiedImages,
};
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedReply, ScriptedTransport};
use trogonai_harness_types::{Credential, Message, ModelId};

use super::*;
use crate::GatewayProvider;

const PARTIAL: &[u8] = b"data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"hola\"}\n\n";

fn turn() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("anthropic/claude-opus-4").expect("a model"),
        messages: vec![Message::user("hola")],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    }
}

fn gateway(reply: ScriptedReply, clock: &FixedClock, cancel: &CancelToken) -> GatewayProvider<ScriptedTransport> {
    GatewayProvider::new(
        ScriptedTransport::new().answering(reply),
        Credential::new("sk-test-secret").expect("a credential"),
    )
    .for_agent_stream(
        crate::retry::DEFAULT_ATTEMPT_LIMIT,
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock.clone())),
        cancel.clone(),
    )
}

fn watch(clock: &FixedClock, cancel: &CancelToken) -> StreamStallWatch {
    StallWindow::for_agent_stream(Arc::new(clock.clone()), Arc::new(FixedTimer::on(clock.clone())))
        .watch(cancel.clone())
}

#[test]
fn cancelling_a_silent_stream_ends_the_read_without_waiting_for_the_stall() {
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    let provider = gateway(ScriptedReply::new(200).body(PARTIAL).pending_body(), &clock, &cancel);
    let mut events = block_on(provider.stream(turn())).expect("an open stream");
    assert!(matches!(block_on(events.next()), Some(Ok(StreamEvent::Content(_)))));

    let (next, ()) = block_on(futures_util::future::join(events.next(), async { cancel.cancel() }));

    assert!(matches!(next, Some(Err(ProviderError::Cancelled))), "{next:?}");
    assert!(block_on(events.next()).is_none());
    assert_eq!(provider.transport().sent().len(), 1);
}

#[test]
fn a_chunk_that_arrives_with_a_cancellation_is_not_delivered() {
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    let mut watch = watch(&clock, &cancel);
    let mut body: ResponseBody = Box::pin(stream::poll_fn(move |_| {
        cancel.cancel();
        Poll::Ready(Some(Ok(Bytes::from_static(b"late"))))
    }));

    assert!(matches!(
        block_on(watch.next_chunk(&mut body)),
        Err(HttpError::Cancelled)
    ));
}

#[test]
fn a_body_that_breaks_after_output_was_served() {
    let clock = FixedClock::new();
    let reply = ScriptedReply::new(200)
        .body(PARTIAL)
        .failing_body(HttpError::Transport {
            message: "connection refused".to_owned(),
            possibly_delivered: false,
        });
    let provider = gateway(reply, &clock, &CancelToken::new());
    let events: Vec<_> = block_on(block_on(provider.stream(turn())).expect("an open stream").collect());

    assert!(matches!(&events[0], Ok(StreamEvent::Content(text)) if text == "hola"));
    assert!(
        matches!(
            &events[1..],
            [Err(ProviderError::Transport { failure, .. })] if failure.delivery == Delivery::PossiblySent
        ),
        "{events:?}"
    );
    assert_eq!(provider.transport().sent().len(), 1);
}

#[test]
fn a_silent_stream_after_output_stalls_once_as_served() {
    let clock = FixedClock::new();
    let provider = gateway(
        ScriptedReply::new(200).body(PARTIAL).pending_body(),
        &clock,
        &CancelToken::new(),
    );
    let events: Vec<_> = block_on(block_on(provider.stream(turn())).expect("an open stream").collect());

    assert!(
        matches!(
            events.as_slice(),
            [Ok(StreamEvent::Content(_)), Err(ProviderError::Transport { failure, .. })]
                if failure.cause == NetworkFailureCause::StreamStalled && failure.delivery == Delivery::PossiblySent
        ),
        "{events:?}"
    );
    assert_eq!(clock.elapsed(), AGENT_STREAM_STALL_TIMEOUT);
}

#[test]
fn a_custom_stream_stall_timeout_is_honored() {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let policy = GatewayRetryPolicy::DEFAULT.with_stream_stall_timeout(Duration::from_secs(1));
    let mut watch = StallWindow::for_agent_stream_with_policy(policy, Arc::new(clock.clone()), Arc::new(timer))
        .watch(CancelToken::new());
    let mut body: ResponseBody = Box::pin(stream::pending());

    let outcome = block_on(watch.next_chunk(&mut body));

    assert!(matches!(outcome, Err(HttpError::StreamStalled)));
    assert_eq!(clock.elapsed(), Duration::from_secs(1));
}

#[test]
fn progress_restarts_the_stall_window() {
    let clock = FixedClock::new();
    let mut watch = watch(&clock, &CancelToken::new());
    clock.advance(AGENT_STREAM_STALL_TIMEOUT);
    watch.mark_progress();
    let mut body: ResponseBody = Box::pin(stream::iter([Ok(Bytes::from_static(b"data"))]));

    assert!(matches!(block_on(watch.next_chunk(&mut body)), Ok(Some(Ok(_)))));
    assert!(matches!(block_on(watch.next_chunk(&mut body)), Ok(None)));
}

#[test]
fn a_response_head_that_never_arrives_times_out() {
    let clock = FixedClock::new();
    let window = StallWindow::for_agent_stream(Arc::new(clock.clone()), Arc::new(FixedTimer::on(clock.clone())));

    let head = block_on(window.head_within_budget(futures_util::future::pending()));

    assert!(matches!(head, Err(HttpError::Timeout)));
    assert_eq!(clock.elapsed(), RESPONSE_HEAD_TIMEOUT);
}
