use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures_channel::{mpsc, oneshot};
use futures_util::future::{Either, select};
use futures_util::{FutureExt, SinkExt, Stream};
use trogonai_harness_contracts::provider::{EventStream, ProviderError, StreamEvent};
use trogonai_harness_gateway::retry::failure_after_output;
use wit_bindgen::rt::async_support::{StreamReader, StreamResult, spawn_local};

use super::{error_from_wit, event_from_wit, wit};
use crate::constants::EVENT_BACKLOG;

type HostEvent = Result<wit::StreamEvent, wit::ProviderError>;
type Bridged = Result<StreamEvent, ProviderError>;

pub(super) trait HostEvents {
    fn read(&mut self) -> impl Future<Output = (StreamResult, Vec<HostEvent>)>;
}

impl HostEvents for StreamReader<HostEvent> {
    fn read(&mut self) -> impl Future<Output = (StreamResult, Vec<HostEvent>)> {
        StreamReader::read(self, Vec::with_capacity(8))
    }
}

pub(super) fn bridge_provider_stream(reader: StreamReader<HostEvent>) -> EventStream {
    let (pump, stream) = connect(reader);
    spawn_local(pump);
    stream
}

pub(super) fn connect(events: impl HostEvents) -> (impl Future<Output = ()>, EventStream) {
    let (sender, receiver) = mpsc::channel(EVENT_BACKLOG);
    let (cancel_sender, cancel_receiver) = oneshot::channel();
    let stream: EventStream = Box::pin(BridgedEventStream {
        receiver,
        cancel: Some(cancel_sender),
    });
    (pump(events, sender, cancel_receiver), stream)
}

async fn pump(events: impl HostEvents, mut sender: mpsc::Sender<Bridged>, cancel: oneshot::Receiver<()>) {
    let mut events = Some(events);
    let mut cancel = std::pin::pin!(cancel.fuse());
    let mut answered = false;
    while let Some(source) = events.as_mut() {
        let (status, items) = {
            let read = std::pin::pin!(source.read());
            match select(cancel.as_mut(), read).await {
                Either::Left(_) => return,
                Either::Right((batch, _)) => batch,
            }
        };
        for item in items {
            let converted = item
                .map_err(error_from_wit)
                .and_then(event_from_wit)
                .map_err(|error| if answered { after_output(error) } else { error });
            let terminal = matches!(converted, Err(_) | Ok(StreamEvent::Finished(_)));
            if terminal {
                // The host holds its single-flight lease until this reader drops.
                events = None;
            } else {
                answered = true;
            }
            if sender.send(converted).await.is_err() || terminal {
                return;
            }
        }
        match status {
            StreamResult::Complete(_) => {}
            StreamResult::Dropped => return,
            StreamResult::Cancelled => {
                drop(events);
                let _ = sender.send(Err(ProviderError::Cancelled)).await;
                return;
            }
        }
    }
}

fn after_output(error: ProviderError) -> ProviderError {
    match error {
        ProviderError::Transport { message, failure } => ProviderError::Transport {
            message,
            failure: failure_after_output(failure),
        },
        error => error,
    }
}

struct BridgedEventStream {
    receiver: mpsc::Receiver<Bridged>,
    cancel: Option<oneshot::Sender<()>>,
}

impl Stream for BridgedEventStream {
    type Item = Bridged;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.receiver).poll_next(context)
    }
}

impl Drop for BridgedEventStream {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
    }
}

#[cfg(test)]
mod tests;
