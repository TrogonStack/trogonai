//! Host-owned provider adapter primitives kept outside active component worlds.

use std::pin::Pin;
use std::sync::atomic::{AtomicU8, Ordering};
use std::task::{Context, Poll};

use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderAdmissionError, ProviderError, RequestData,
};
use trogonai_harness_gateway::retry::failure_after_output;
use wasmtime::StoreContextMut;
use wasmtime::component::{Destination, StreamProducer, StreamResult};

use crate::provider_component::trogonstack::trogonai_provider::types as wit;
use crate::provider_conversion::{ProviderConversionError, error_to_wit, event_to_wit, request_from_wit};

mod constants;
use constants::{ADMITTED, CANCELLED, READY, STALE};

/// Host-owned authority to deliver one request exactly once.
#[derive(Debug, Default)]
pub struct HostProviderAdmission {
    state: AtomicU8,
}

impl HostProviderAdmission {
    /// Prevents a request that has not yet been admitted from reaching the provider.
    pub fn cancel(&self) {
        let _ = self
            .state
            .compare_exchange(READY, CANCELLED, Ordering::AcqRel, Ordering::Acquire);
    }

    /// Invalidates a request whose host-owned authority generation changed.
    pub fn mark_stale(&self) {
        let _ = self
            .state
            .compare_exchange(READY, STALE, Ordering::AcqRel, Ordering::Acquire);
    }

    /// Whether this authority was consumed for delivery.
    #[must_use]
    pub fn was_admitted(&self) -> bool {
        self.state.load(Ordering::Acquire) == ADMITTED
    }
}

impl ProviderAdmission for HostProviderAdmission {
    fn admit(&self) -> Result<(), ProviderAdmissionError> {
        self.state
            .compare_exchange(READY, ADMITTED, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|state| {
                ProviderAdmissionError::Refused(
                    match state {
                        ADMITTED => "provider request was already admitted",
                        CANCELLED => "provider request was cancelled before admission",
                        STALE => "provider request authority is stale",
                        _ => "provider request admission state is invalid",
                    }
                    .to_owned(),
                )
            })
    }
}

/// Validates a component request before consuming its host-owned delivery authority.
pub fn convert_and_admit(
    request: wit::TurnRequest,
    admission: &HostProviderAdmission,
) -> Result<RequestData, HostProviderAdapterError> {
    let request = request_from_wit(request)?;
    admission.admit()?;
    Ok(request)
}

/// A host-provider request failed before a backend could accept it.
#[derive(Debug, thiserror::Error)]
pub enum HostProviderAdapterError {
    /// The component request was malformed.
    #[error(transparent)]
    Conversion(#[from] ProviderConversionError),
    /// Host-owned delivery authority was unavailable or already consumed.
    #[error(transparent)]
    Admission(#[from] ProviderAdmissionError),
}

enum ProducerStep {
    Item(Box<Result<wit::StreamEvent, wit::ProviderError>>),
    End,
    Cancelled,
    Readiness,
}

/// One-item-at-a-time bridge from a native provider stream to a component stream.
pub struct NativeEventProducer {
    stream: Option<EventStream>,
    answered: bool,
}

impl NativeEventProducer {
    /// Wraps a native stream without reading or buffering from it.
    #[must_use]
    pub fn new(stream: EventStream) -> Self {
        Self {
            stream: Some(stream),
            answered: false,
        }
    }

    /// Lets the backend observe its own end once, then frees its lease.
    fn release(&mut self, cx: &mut Context<'_>) {
        if let Some(mut stream) = self.stream.take() {
            let _ = stream.as_mut().poll_next(cx);
        }
    }

    fn poll_step(&mut self, cx: &mut Context<'_>, capacity: usize, finish: bool) -> Poll<ProducerStep> {
        if finish {
            self.stream.take();
            return Poll::Ready(ProducerStep::Cancelled);
        }
        if capacity == 0 {
            return Poll::Ready(ProducerStep::Readiness);
        }
        let Some(stream) = &mut self.stream else {
            return Poll::Ready(ProducerStep::End);
        };
        match stream.as_mut().poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => {
                self.stream.take();
                Poll::Ready(ProducerStep::End)
            }
            Poll::Ready(Some(event)) => {
                let item = match event {
                    Ok(event) => event_to_wit(event).map_err(|error| wit::ProviderError::Malformed(error.to_string())),
                    Err(ProviderError::Transport { message, failure }) if self.answered => {
                        Err(error_to_wit(ProviderError::Transport {
                            message,
                            failure: failure_after_output(failure),
                        }))
                    }
                    Err(error) => Err(error_to_wit(error)),
                };
                if matches!(item, Err(_) | Ok(wit::StreamEvent::Finished(_))) {
                    self.release(cx);
                } else {
                    self.answered = true;
                }
                Poll::Ready(ProducerStep::Item(Box::new(item)))
            }
        }
    }
}

impl<D: 'static> StreamProducer<D> for NativeEventProducer {
    type Item = Result<wit::StreamEvent, wit::ProviderError>;
    type Buffer = Option<Self::Item>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut store: StoreContextMut<'a, D>,
        mut destination: Destination<'a, Self::Item, Self::Buffer>,
        finish: bool,
    ) -> Poll<Result<StreamResult, wasmtime::Error>> {
        // `None` is a host reader, which takes whatever is written.
        let capacity = destination.remaining(&mut store)?.unwrap_or(1);
        match self.poll_step(cx, capacity, finish) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(ProducerStep::Item(item)) => {
                destination.set_buffer(Some(*item));
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(ProducerStep::End) => Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Ready(ProducerStep::Cancelled) => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Ready(ProducerStep::Readiness) => Poll::Ready(Ok(StreamResult::Completed)),
        }
    }
}

#[cfg(test)]
mod tests;
