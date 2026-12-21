use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Instant;

use async_trait::async_trait;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_types::{FinishReason, ModelId, ProviderCompletion};
use trogonai_harness_wasmtime_host::HostProviderBackend;
use trogonai_harness_wasmtime_host::HostState;
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::{
    Observation, SessionEvent, TurnOutcome,
};
use wasmtime::StoreContextMut;
use wasmtime::component::{Source, StreamConsumer, StreamResult};

pub const ANSWER: &str = "one two three four five six seven eight ";

#[derive(Default)]
pub struct Lifetimes {
    pub created: AtomicUsize,
    pub dropped: AtomicUsize,
    pub live: AtomicUsize,
    pub peak: AtomicUsize,
}

impl Lifetimes {
    pub fn acquire(self: &Arc<Self>) -> Lifetime {
        self.created.fetch_add(1, Ordering::SeqCst);
        let live = self.live.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(live, Ordering::SeqCst);
        Lifetime(Arc::clone(self))
    }

    pub fn assert_released(&self, expected: usize) {
        assert_eq!(self.created.load(Ordering::SeqCst), expected);
        assert_eq!(self.dropped.load(Ordering::SeqCst), expected);
        assert_eq!(self.live.load(Ordering::SeqCst), 0);
    }
}

pub struct Lifetime(Arc<Lifetimes>);

impl Drop for Lifetime {
    fn drop(&mut self) {
        self.0.live.fetch_sub(1, Ordering::SeqCst);
        self.0.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

pub struct Provider {
    pub streams: Arc<Lifetimes>,
    pub parked: tokio::sync::mpsc::UnboundedSender<()>,
}

#[async_trait]
impl HostProviderBackend for Provider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let park = request
            .messages
            .iter()
            .any(|message| message.content().map(crate::support::runtime_note::without_note) == Some("park"));
        let events = if park {
            VecDeque::new()
        } else {
            ANSWER
                .split_inclusive(' ')
                .map(|chunk| Ok(StreamEvent::Content(chunk.to_owned())))
                .chain([Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                    content: Some(ANSWER.to_owned()),
                    finish_reason: Some(FinishReason::Stop),
                    ..ProviderCompletion::default()
                })))])
                .collect()
        };
        Ok(Box::pin(ObservedStream {
            events,
            parked: park.then(|| self.parked.clone()),
            park,
            _lifetime: self.streams.acquire(),
        }))
    }
}

struct ObservedStream {
    events: VecDeque<Result<StreamEvent, ProviderError>>,
    parked: Option<tokio::sync::mpsc::UnboundedSender<()>>,
    park: bool,
    _lifetime: Lifetime,
}

impl futures_util::Stream for ObservedStream {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if let Some(event) = this.events.pop_front() {
            return Poll::Ready(Some(event));
        }
        if let Some(parked) = this.parked.take() {
            parked.send(()).expect("park observer alive");
        }
        if this.park { Poll::Pending } else { Poll::Ready(None) }
    }
}

#[derive(Default)]
pub struct Delivery {
    pub text: String,
    pub events: usize,
    pub finished: Vec<TurnOutcome>,
    pub first_text: Option<Instant>,
}

pub struct Capture {
    pub delivery: Delivery,
    pub done: Option<tokio::sync::oneshot::Sender<Delivery>>,
    pub _lifetime: Lifetime,
}

impl StreamConsumer<HostState> for Capture {
    type Item = SessionEvent;

    fn poll_consume(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, SessionEvent>,
        _: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let this = self.get_mut();
        let mut events = Vec::with_capacity(32);
        source.read(store, &mut events)?;
        for event in events {
            this.delivery.events += 1;
            match event.event {
                Observation::TextChunk(chunk) => {
                    this.delivery.first_text.get_or_insert_with(Instant::now);
                    this.delivery.text.push_str(&chunk.text);
                }
                Observation::TurnFinished(outcome) => this.delivery.finished.push(outcome),
                _ => {}
            }
        }
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some(done) = self.done.take() {
            let _ = done.send(std::mem::take(&mut self.delivery));
        }
    }
}
