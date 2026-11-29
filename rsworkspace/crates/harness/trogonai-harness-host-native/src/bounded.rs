//! Queues between threads, each with a ceiling.
//!
//! A producer that outruns its consumer waits, or is refused, instead of
//! growing this process without limit.

mod constants;

use std::future::poll_fn;

use futures_channel::mpsc::{SendError, Sender};

pub(crate) use constants::{EVENT_BACKLOG, FULL_QUEUE_RETRY, REQUEST_BACKLOG};

/// Waits for room in `sender`'s queue, then queues `item`.
///
/// Only for a thread that has nothing else to do while it waits: the wait ends
/// when the consumer reads, or when it is gone.
///
/// # Errors
///
/// Returns [`SendError`] when the receiving end has been dropped or closed.
pub(crate) fn send_waiting<T>(sender: &mut Sender<T>, item: T) -> Result<(), SendError> {
    futures_executor::block_on(poll_fn(|context| sender.poll_ready(context)))?;
    sender.start_send(item)
}

/// Queues `item` on `sender`, sleeping while the queue is full.
///
/// For a thread that may already be inside an executor, where [`send_waiting`]
/// cannot block on a future.
///
/// # Errors
///
/// Returns [`SendError`] when the receiving end has been dropped or closed.
pub(crate) fn send_sleeping<T>(sender: &mut Sender<T>, item: T) -> Result<(), SendError> {
    let mut item = item;
    loop {
        match sender.try_send(item) {
            Ok(()) => return Ok(()),
            Err(refused) if refused.is_full() => {
                item = refused.into_inner();
                std::thread::sleep(FULL_QUEUE_RETRY);
            }
            Err(refused) => return Err(refused.into_send_error()),
        }
    }
}

/// The sending end of a component thread's request queue, shared between the
/// callers that hold the component.
///
/// A request that finds the queue full is refused rather than waited for.
pub(crate) struct Requests<T>(std::sync::Mutex<Sender<T>>);

impl<T> Requests<T> {
    /// A queue and the end the component's thread reads.
    pub(crate) fn new() -> (Self, futures_channel::mpsc::Receiver<T>) {
        let (sender, receiver) = futures_channel::mpsc::channel(REQUEST_BACKLOG);
        (Self(std::sync::Mutex::new(sender)), receiver)
    }

    /// Queues `request`; `false` when the queue is full or closed.
    pub(crate) fn offer(&self, request: T) -> bool {
        self.0.lock().is_ok_and(|mut sender| sender.try_send(request).is_ok())
    }

    /// Stops taking requests; the ones already queued are still read.
    pub(crate) fn close(&self) {
        if let Ok(mut sender) = self.0.lock() {
            sender.close_channel();
        }
    }
}
