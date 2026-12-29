use std::cell::Cell;
use std::collections::VecDeque;
use std::rc::Rc;

use futures_util::StreamExt;
use futures_util::future::join;
use trogonai_harness_contracts::provider::{Delivery, NetworkFailureCause};

use super::*;

fn block_on<T>(future: impl Future<Output = T>) -> T {
    future
        .now_or_never()
        .expect("a scripted host stream completes synchronously")
}

struct ScriptedHost {
    batches: VecDeque<(StreamResult, Vec<HostEvent>)>,
    end: Option<StreamResult>,
    released: Rc<Cell<bool>>,
    reads: Rc<Cell<usize>>,
}

impl ScriptedHost {
    fn new(batches: Vec<Vec<HostEvent>>) -> Self {
        Self {
            batches: batches
                .into_iter()
                .map(|batch| (StreamResult::Complete(batch.len()), batch))
                .collect(),
            end: Some(StreamResult::Dropped),
            released: Rc::default(),
            reads: Rc::default(),
        }
    }

    fn ending(mut self, end: Option<StreamResult>) -> Self {
        self.end = end;
        self
    }
}

impl HostEvents for ScriptedHost {
    async fn read(&mut self) -> (StreamResult, Vec<HostEvent>) {
        self.reads.set(self.reads.get() + 1);
        if let Some(batch) = self.batches.pop_front() {
            return batch;
        }
        match self.end {
            Some(end) => (end, Vec::new()),
            None => std::future::pending().await,
        }
    }
}

impl Drop for ScriptedHost {
    fn drop(&mut self) {
        self.released.set(true);
    }
}

fn content(text: &str) -> HostEvent {
    Ok(wit::StreamEvent::Content(text.to_owned()))
}

fn finished() -> HostEvent {
    Ok(wit::StreamEvent::Finished(wit::TurnOutcome {
        content: Some("done".to_owned()),
        tool_calls: Vec::new(),
        generation_id: None,
        served_provider: None,
        served_service_tier: None,
        usage: wit::ProviderUsage {
            input_tokens: Some(3),
            output_tokens: Some(2),
            cache_read_tokens: None,
            cache_write_tokens: None,
            reasoning_tokens: None,
        },
        billing: None,
        generation_metadata_invalid: false,
        delivery_ambiguous: false,
        provider_result_fault: None,
        provider_failure_cause: None,
        provider_failure_detail: None,
        provider_state_json: None,
        finish_reason: Some(wit::FinishReason::Stop),
    }))
}

fn unsent(cause: wit::NetworkFailureCause) -> HostEvent {
    Err(wit::ProviderError::Transport(wit::TransportError {
        message: "connection lost".to_owned(),
        failure: wit::NetworkFailure {
            cause,
            delivery: wit::Delivery::DefinitelyUnsent,
        },
    }))
}

fn drain(host: ScriptedHost) -> Vec<Bridged> {
    let released = Rc::clone(&host.released);
    let (pump, stream) = connect(host);
    let ((), events) = block_on(join(pump, stream.collect::<Vec<_>>()));
    assert!(released.get());
    events
}

#[test]
fn events_arrive_in_order_and_the_host_is_released_at_the_outcome() {
    let host = ScriptedHost::new(vec![
        vec![content("a"), Ok(wit::StreamEvent::Reasoning("b".to_owned()))],
        vec![finished(), content("late")],
    ])
    .ending(None);
    let released = Rc::clone(&host.released);
    let (pump, mut stream) = connect(host);

    block_on(pump);

    assert!(released.get());
    let events = block_on(stream.by_ref().collect::<Vec<_>>());
    assert!(matches!(
        events.as_slice(),
        [
            Ok(StreamEvent::Content(text)),
            Ok(StreamEvent::Reasoning(thought)),
            Ok(StreamEvent::Finished(outcome)),
        ] if text == "a" && thought == "b" && outcome.usage.output_tokens == Some(2)
    ));
}

#[test]
fn an_error_ends_the_stream_and_releases_the_host() {
    let host = ScriptedHost::new(vec![vec![
        content("a"),
        Err(wit::ProviderError::Cancelled),
        content("late"),
        finished(),
    ]])
    .ending(None);

    let events = drain(host);

    assert!(matches!(
        events.as_slice(),
        [Ok(StreamEvent::Content(_)), Err(ProviderError::Cancelled)]
    ));
}

#[test]
fn an_unreadable_event_ends_the_stream_as_malformed() {
    let events = drain(ScriptedHost::new(vec![vec![
        Ok(wit::StreamEvent::ToolCallStarted(wit::ToolCallStarted {
            id: String::new(),
            name: "read_file".to_owned(),
        })),
        finished(),
    ]]));

    assert!(matches!(events.as_slice(), [Err(ProviderError::Malformed(_))]));
}

#[test]
fn a_stream_cut_off_before_its_outcome_ends_without_one() {
    let events = drain(ScriptedHost::new(vec![vec![content("a")]]));

    assert!(matches!(events.as_slice(), [Ok(StreamEvent::Content(_))]));
}

#[test]
fn a_cancelled_host_read_is_reported_as_cancellation() {
    let events = drain(ScriptedHost::new(vec![vec![content("a")]]).ending(Some(StreamResult::Cancelled)));

    assert!(matches!(
        events.as_slice(),
        [Ok(StreamEvent::Content(_)), Err(ProviderError::Cancelled)]
    ));
}

#[test]
fn dropping_the_stream_releases_a_silent_host() {
    let host = ScriptedHost::new(Vec::new()).ending(None);
    let released = Rc::clone(&host.released);
    let (pump, stream) = connect(host);

    let mut pump = std::pin::pin!(pump);
    assert!(pump.as_mut().now_or_never().is_none());
    assert!(!released.get());
    drop(stream);
    block_on(pump);

    assert!(released.get());
}

#[test]
fn a_stream_dropped_before_it_is_read_takes_nothing_from_the_host() {
    let host = ScriptedHost::new(vec![vec![content("a"), finished()]]);
    let released = Rc::clone(&host.released);
    let reads = Rc::clone(&host.reads);
    let (pump, stream) = connect(host);
    drop(stream);

    block_on(pump);

    assert_eq!(reads.get(), 0);
    assert!(released.get());
}

#[test]
fn a_failure_before_any_output_keeps_its_proof_that_nothing_was_sent() {
    let events = drain(ScriptedHost::new(vec![vec![unsent(
        wit::NetworkFailureCause::ConnectivityLost,
    )]]));

    assert!(matches!(
        events.as_slice(),
        [Err(ProviderError::Transport { failure, .. })]
            if failure.delivery == Delivery::DefinitelyUnsent
                && failure.cause == NetworkFailureCause::ConnectivityLost
    ));
}

#[test]
fn a_failure_after_output_or_a_tool_start_was_served() {
    let started = || {
        Ok(wit::StreamEvent::ToolCallStarted(wit::ToolCallStarted {
            id: "call-1".to_owned(),
            name: "web_search".to_owned(),
        }))
    };
    for first in [content("a"), Ok(wit::StreamEvent::Reasoning("b".to_owned())), started()] {
        let events = drain(ScriptedHost::new(vec![
            vec![first],
            vec![unsent(wit::NetworkFailureCause::ConnectivityLost)],
        ]));
        assert!(
            matches!(
                events.as_slice(),
                [Ok(_), Err(ProviderError::Transport { failure, .. })]
                    if failure.delivery == Delivery::PossiblySent
                        && failure.cause == NetworkFailureCause::TransportInterrupted
            ),
            "{events:?}"
        );
    }
}

#[test]
fn an_uncertain_outcome_after_output_stays_uncertain() {
    let events = drain(ScriptedHost::new(vec![vec![
        content("a"),
        Err(wit::ProviderError::Malformed(ProviderError::WIT_OUTCOME_UNKNOWN.into())),
    ]]));

    assert!(matches!(
        events.as_slice(),
        [Ok(_), Err(ProviderError::OutcomeUnknown(_))]
    ));
}
