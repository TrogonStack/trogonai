//! Session-local delivery primitives for the typed MCP component contract.
//!
//! The native MCP runtime remains the authority for server state, cancellation,
//! and current generations. [`crate::mcp_broker`] lets that owner feed these
//! primitives over a Send channel without moving protocol state into Wasmtime.
//! No active component world imports the broker until native bootstrap provides
//! that owner.

use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use tokio::sync::Notify;
use tokio::sync::mpsc;
use trogonai_harness_mcp::tool_subscription::FeatureInvalidation;

/// A configured server selected by the host.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ServerIdentity(String);

impl ServerIdentity {
    /// Retains a host-resolved server identity.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The configured name used by the native runtime.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn retained_capacity_bytes(&self) -> usize {
        self.0.capacity()
    }
}

/// A host-minted request identity within one server connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RequestIdentity(u64);

impl RequestIdentity {
    /// Retains the host-generated request id.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// The request id carried by the native runtime.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// The native identities that make an event or pending answer current.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BrokerEpoch {
    /// Configured runtime generation.
    pub runtime: u64,
    /// Connected transport generation.
    pub connection: u64,
    /// Protocol client generation.
    pub client: u64,
    /// Published catalog generation.
    pub catalog: u64,
    /// Request generation within the connection.
    pub request: u64,
    /// Credential generation used by the request.
    pub authentication: u64,
}

/// Identity shared by every event emitted for one operation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OperationIdentity {
    /// Configured server that owns the request.
    pub server: ServerIdentity,
    /// Host-minted request identity.
    pub request: RequestIdentity,
}

/// A monotonically increasing position within one event stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EventSequence(u64);

impl EventSequence {
    /// The sequence number presented to the component boundary.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// A typed event and its host-assigned order.
#[derive(Clone, Debug, PartialEq)]
pub struct SequencedEvent<T> {
    /// Host-assigned stream position.
    pub sequence: EventSequence,
    /// Typed event payload.
    pub value: T,
}

/// Catalogs that may be invalidated by a native subscription.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CatalogKind {
    /// Tool definitions.
    Tools,
    /// Resources and individual resource reads.
    Resources,
    /// Resource templates.
    ResourceTemplates,
    /// Prompt definitions.
    Prompts,
}

/// Typed server changes. No server-controlled method name crosses this boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// A discoverable catalog changed.
    Catalog(CatalogKind),
    /// One subscribed resource changed.
    ResourceUpdated(String),
    /// The transport connection was lost.
    ConnectionLost,
    /// The authentication state changed.
    AuthenticationChanged,
    /// The session lost authority for this server.
    Revoked,
}

/// Typed events produced while an MCP operation is running.
#[derive(Clone, Debug, PartialEq)]
pub enum OperationEvent {
    /// Bounded progress reported by the native runtime.
    Progress {
        /// Work completed.
        completed: f64,
        /// Total work, when known.
        total: Option<f64>,
        /// Bounded server message, when present.
        message: Option<String>,
    },
    /// The operation transferred a single-use pending answer.
    InputRequired,
    /// An interactive request advanced without completing the operation.
    InputProgress,
    /// A legacy URL interaction completed.
    UrlCompletion,
    /// The operation completed.
    Completed,
}

impl From<&trogonai_harness_mcp::Progress> for OperationEvent {
    fn from(value: &trogonai_harness_mcp::Progress) -> Self {
        Self::Progress {
            completed: value.progress,
            total: value.total,
            message: value.message.clone(),
        }
    }
}

impl From<trogonai_harness_mcp::tool_subscription::FeatureInvalidation> for CatalogKind {
    fn from(value: trogonai_harness_mcp::tool_subscription::FeatureInvalidation) -> Self {
        match value {
            FeatureInvalidation::Tools => Self::Tools,
            FeatureInvalidation::Resources | FeatureInvalidation::ResourceRead => Self::Resources,
            FeatureInvalidation::ResourceTemplates => Self::ResourceTemplates,
            FeatureInvalidation::Prompts => Self::Prompts,
        }
    }
}

/// A server-level change whose source and freshness are explicit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeEvent {
    /// Configured server that produced the change.
    pub server: ServerIdentity,
    /// Native generations current when the change was published.
    pub epoch: BrokerEpoch,
    /// Typed change payload.
    pub value: Change,
}

/// An event whose source and freshness are explicit.
#[derive(Clone, Debug, PartialEq)]
pub struct BrokerEvent<T> {
    /// Native operation that produced the event.
    pub operation: OperationIdentity,
    /// Native generations current when the event was published.
    pub epoch: BrokerEpoch,
    /// Typed operation payload.
    pub value: T,
}

/// Shared cancellation owned by the host-side stream lifetime.
#[derive(Debug, Default)]
struct CancellationState {
    cancelled: AtomicBool,
    notify: Notify,
}

/// Shared cancellation owned by the host-side stream lifetime.
#[derive(Clone, Debug, Default)]
pub struct StreamCancellation(Arc<CancellationState>);

impl StreamCancellation {
    /// Whether the stream owner has abandoned the operation.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }

    /// Signals cancellation to every producer and pending answer.
    pub fn cancel(&self) {
        if !self.0.cancelled.swap(true, Ordering::AcqRel) {
            self.0.notify.notify_waiters();
        }
    }

    /// Waits until the guest drops or explicitly cancels the stream.
    pub async fn cancelled(&self) {
        loop {
            let notified = self.0.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

/// Why an event could not be accepted without losing work.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum DeliveryError<T> {
    /// The queue is full and returns the event without discarding it.
    #[error("MCP event stream capacity exceeded")]
    Overflow(T),
    /// The sequence space is exhausted and returns the event.
    #[error("MCP event stream sequence exhausted")]
    SequenceExhausted(T),
    /// The stream lifetime ended and returns the event.
    #[error("MCP event stream was cancelled")]
    Cancelled(T),
}

/// A bounded FIFO whose owner also owns cancellation of the native operation.
#[derive(Debug)]
pub struct BoundedEventStream<T> {
    capacity: NonZeroUsize,
    pending: VecDeque<SequencedEvent<T>>,
    next_sequence: u64,
    cancellation: StreamCancellation,
}

impl<T> BoundedEventStream<T> {
    /// Creates a stream with an explicit non-zero host policy limit.
    #[must_use]
    pub fn new(capacity: NonZeroUsize) -> Self {
        Self {
            capacity,
            pending: VecDeque::with_capacity(capacity.get()),
            next_sequence: 0,
            cancellation: StreamCancellation::default(),
        }
    }

    /// A cancellation handle for the native operation feeding this stream.
    #[must_use]
    pub fn cancellation(&self) -> StreamCancellation {
        self.cancellation.clone()
    }

    /// Enqueues one event or returns ownership to the producer on refusal.
    pub fn push(&mut self, value: T) -> Result<EventSequence, DeliveryError<T>> {
        if self.cancellation.is_cancelled() {
            return Err(DeliveryError::Cancelled(value));
        }
        if self.pending.len() == self.capacity.get() {
            return Err(DeliveryError::Overflow(value));
        }
        let Some(next_sequence) = self.next_sequence.checked_add(1) else {
            return Err(DeliveryError::SequenceExhausted(value));
        };
        let sequence = EventSequence(self.next_sequence);
        self.next_sequence = next_sequence;
        self.pending.push_back(SequencedEvent { sequence, value });
        Ok(sequence)
    }

    /// Reads the oldest accepted event.
    pub fn pop(&mut self) -> Option<SequencedEvent<T>> {
        self.pending.pop_front()
    }
}

impl<T> Drop for BoundedEventStream<T> {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

#[derive(Debug)]
struct EventByteState {
    capacity: NonZeroUsize,
    retained: AtomicUsize,
}

#[derive(Clone, Debug)]
pub(crate) struct EventByteBudget(Arc<EventByteState>);

impl EventByteBudget {
    pub(crate) fn new(capacity: NonZeroUsize) -> Self {
        Self(Arc::new(EventByteState {
            capacity,
            retained: AtomicUsize::new(0),
        }))
    }

    fn reserve(&self, bytes: usize) -> Option<EventByteLease> {
        let mut retained = self.0.retained.load(Ordering::Acquire);
        loop {
            let next = retained
                .checked_add(bytes)
                .filter(|next| *next <= self.0.capacity.get())?;
            match self
                .0
                .retained
                .compare_exchange_weak(retained, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(current) => retained = current,
            }
        }
        Some(EventByteLease {
            budget: self.clone(),
            bytes,
        })
    }
}

#[derive(Debug)]
struct EventByteLease {
    budget: EventByteBudget,
    bytes: usize,
}

impl Drop for EventByteLease {
    fn drop(&mut self) {
        self.budget.0.retained.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

#[derive(Debug)]
struct ByteAdmission<T> {
    budget: EventByteBudget,
    item_limit: NonZeroUsize,
    measure: fn(&T) -> Option<usize>,
    retirement: Arc<Mutex<ChargedSlotRegistry<T>>>,
}

impl<T> Clone for ByteAdmission<T> {
    fn clone(&self) -> Self {
        Self {
            budget: self.budget.clone(),
            item_limit: self.item_limit,
            measure: self.measure,
            retirement: Arc::clone(&self.retirement),
        }
    }
}

impl<T> ByteAdmission<T> {
    fn event_bytes(&self, value: &T) -> Option<usize> {
        let bytes = std::mem::size_of::<QueuedEvent<T>>()
            .checked_add(std::mem::size_of::<Mutex<Option<ChargedEvent<T>>>>())?
            .checked_add(std::mem::size_of::<Weak<Mutex<Option<ChargedEvent<T>>>>>())?
            .checked_add((self.measure)(value)?)?;
        (bytes <= self.item_limit.get()).then_some(bytes)
    }
}

type ChargedSlot<T> = Mutex<Option<ChargedEvent<T>>>;
type ChargedSlotReferences<T> = Box<[Weak<ChargedSlot<T>>]>;

#[derive(Debug)]
struct ChargedSlotRegistry<T> {
    closed: bool,
    slots: ChargedSlotReferences<T>,
}

impl<T> ChargedSlotRegistry<T> {
    fn new(capacity: NonZeroUsize) -> Self {
        // One receive can have released its queue permit before taking its charge.
        // The remaining registrations are bounded by queued or reserved permits.
        let slots = (0..=capacity.get()).map(|_| Weak::new()).collect();
        Self { closed: false, slots }
    }

    #[expect(
        clippy::expect_used,
        reason = "the channel permits bound how many charged slots can be registered at once"
    )]
    fn register(&mut self, slot: &Arc<ChargedSlot<T>>) -> bool {
        if self.closed {
            return false;
        }
        let entry = self
            .slots
            .iter_mut()
            .find(|entry| entry.strong_count() == 0)
            .expect("channel permits bound charged slot registrations");
        *entry = Arc::downgrade(slot);
        true
    }

    fn unregister(&mut self, slot: &Arc<ChargedSlot<T>>) {
        if let Some(entry) = self.slots.iter_mut().find(|entry| entry.as_ptr() == Arc::as_ptr(slot)) {
            *entry = Weak::new();
        }
    }

    fn close(&mut self) -> ChargedSlotReferences<T> {
        self.closed = true;
        std::mem::take(&mut self.slots)
    }
}

#[derive(Debug)]
struct ChargedEvent<T> {
    event: SequencedEvent<T>,
    bytes: EventByteLease,
}

impl<T> ChargedEvent<T> {
    fn into_event(self) -> SequencedEvent<T> {
        let Self { event, bytes } = self;
        drop(bytes);
        event
    }
}

#[derive(Debug)]
enum QueuedEvent<T> {
    Direct(SequencedEvent<T>),
    Charged(Arc<Mutex<Option<ChargedEvent<T>>>>),
}

impl<T> QueuedEvent<T> {
    fn into_event(self) -> Option<SequencedEvent<T>> {
        match self {
            Self::Direct(event) => Some(event),
            Self::Charged(slot) => take_charged_event(&slot).map(ChargedEvent::into_event),
        }
    }
}

fn take_charged_event<T>(slot: &Mutex<Option<ChargedEvent<T>>>) -> Option<ChargedEvent<T>> {
    slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
}

/// The producer half of a bounded, host-sequenced event channel.
#[derive(Debug)]
pub struct EventSink<T> {
    sender: mpsc::Sender<QueuedEvent<T>>,
    next_sequence: Arc<AtomicU64>,
    cancellation: StreamCancellation,
    byte_admission: Option<ByteAdmission<T>>,
}

impl<T> Clone for EventSink<T> {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
            next_sequence: Arc::clone(&self.next_sequence),
            cancellation: self.cancellation.clone(),
            byte_admission: self.byte_admission.clone(),
        }
    }
}

impl<T> EventSink<T> {
    /// Returns the cancellation shared with the guest-owned stream.
    #[must_use]
    pub fn cancellation(&self) -> StreamCancellation {
        self.cancellation.clone()
    }

    /// Enqueues one event without waiting for queue capacity or discarding earlier work.
    pub fn try_send(&self, value: T) -> Result<EventSequence, DeliveryError<T>> {
        if self.cancellation.is_cancelled() {
            return Err(DeliveryError::Cancelled(value));
        }
        let measured = match &self.byte_admission {
            Some(admission) => match admission.event_bytes(&value) {
                Some(bytes) => Some(bytes),
                None => return Err(DeliveryError::Overflow(value)),
            },
            None => None,
        };
        let permit = match self.sender.try_reserve() {
            Ok(permit) => permit,
            Err(mpsc::error::TrySendError::Full(_)) => {
                return Err(DeliveryError::Overflow(value));
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.cancellation.cancel();
                return Err(DeliveryError::Cancelled(value));
            }
        };
        let bytes = match (&self.byte_admission, measured) {
            (Some(admission), Some(bytes)) => match admission.budget.reserve(bytes) {
                Some(lease) => Some(lease),
                None => return Err(DeliveryError::Overflow(value)),
            },
            _ => None,
        };
        let mut current = self.next_sequence.load(Ordering::Acquire);
        let sequence = loop {
            let Some(next) = current.checked_add(1) else {
                return Err(DeliveryError::SequenceExhausted(value));
            };
            match self
                .next_sequence
                .compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(sequence) => break EventSequence(sequence),
                Err(observed) => current = observed,
            }
        };
        let event = SequencedEvent { sequence, value };
        if let Some(bytes) = bytes {
            let slot = Arc::new(Mutex::new(Some(ChargedEvent { event, bytes })));
            let registered = self.byte_admission.as_ref().is_some_and(|admission| {
                admission
                    .retirement
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .register(&slot)
            });
            if registered {
                permit.send(QueuedEvent::Charged(slot));
            } else {
                drop(take_charged_event(&slot));
            }
        } else {
            permit.send(QueuedEvent::Direct(event));
        }
        Ok(sequence)
    }
}

/// The single-consumer half of a bounded event channel.
#[derive(Debug)]
pub struct EventStream<T> {
    receiver: mpsc::Receiver<QueuedEvent<T>>,
    cancellation: StreamCancellation,
    retirement: Option<Arc<Mutex<ChargedSlotRegistry<T>>>>,
}

impl<T> EventStream<T> {
    /// Waits for the next host-sequenced event.
    pub async fn recv(&mut self) -> Option<SequencedEvent<T>> {
        while let Some(queued) = self.receiver.recv().await {
            if let (Some(retirement), QueuedEvent::Charged(slot)) = (&self.retirement, &queued) {
                retirement
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .unregister(slot);
            }
            if let Some(event) = queued.into_event() {
                return Some(event);
            }
        }
        None
    }

    /// Returns the cancellation shared with every producer.
    #[must_use]
    pub fn cancellation(&self) -> StreamCancellation {
        self.cancellation.clone()
    }
}

impl<T> Drop for EventStream<T> {
    fn drop(&mut self) {
        let slots = self.retirement.as_ref().map(|retirement| {
            retirement
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .close()
        });
        self.cancellation.cancel();
        self.receiver.close();
        if let Some(slots) = slots {
            for slot in slots.iter().filter_map(Weak::upgrade) {
                drop(take_charged_event(&slot));
            }
        }
    }
}

/// Creates one bounded event channel whose receiver owns operation lifetime.
#[must_use]
pub fn event_channel<T>(capacity: NonZeroUsize) -> (EventSink<T>, EventStream<T>) {
    make_event_channel(capacity, None)
}

pub(crate) fn byte_bounded_event_channel<T>(
    capacity: NonZeroUsize,
    budget: EventByteBudget,
    item_limit: NonZeroUsize,
    measure: fn(&T) -> Option<usize>,
) -> (EventSink<T>, EventStream<T>) {
    make_event_channel(
        capacity,
        Some(ByteAdmission {
            budget,
            item_limit,
            measure,
            retirement: Arc::new(Mutex::new(ChargedSlotRegistry::new(capacity))),
        }),
    )
}

fn make_event_channel<T>(
    capacity: NonZeroUsize,
    byte_admission: Option<ByteAdmission<T>>,
) -> (EventSink<T>, EventStream<T>) {
    let (sender, receiver) = mpsc::channel(capacity.get());
    let cancellation = StreamCancellation::default();
    let retirement = byte_admission
        .as_ref()
        .map(|admission| Arc::clone(&admission.retirement));
    (
        EventSink {
            sender,
            next_sequence: Arc::new(AtomicU64::new(0)),
            cancellation: cancellation.clone(),
            byte_admission,
        },
        EventStream {
            receiver,
            cancellation,
            retirement,
        },
    )
}

/// A single-use pending answer retained by the host.
#[derive(Debug)]
pub struct PendingAnswer {
    operation: OperationIdentity,
    epoch: BrokerEpoch,
    cancellation: StreamCancellation,
    settled: bool,
}

/// Why a pending answer was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AnswerError {
    /// At least one native generation changed.
    #[error("the MCP operation is no longer current")]
    Stale,
    /// The request identity differs or the answer was already accepted.
    #[error("the MCP answer does not belong to this operation")]
    Conflict,
    /// The stream owner abandoned the operation.
    #[error("the MCP operation was cancelled")]
    Cancelled,
}

impl PendingAnswer {
    /// Captures native identity when the input request is published.
    #[must_use]
    pub fn new(operation: OperationIdentity, epoch: BrokerEpoch, cancellation: StreamCancellation) -> Self {
        Self {
            operation,
            epoch,
            cancellation,
            settled: false,
        }
    }

    /// Accepts one answer only while every host-owned identity remains current.
    pub fn accept(&mut self, operation: &OperationIdentity, current: BrokerEpoch) -> Result<(), AnswerError> {
        if self.cancellation.is_cancelled() {
            return Err(AnswerError::Cancelled);
        }
        if self.settled || operation != &self.operation {
            return Err(AnswerError::Conflict);
        }
        if current != self.epoch {
            return Err(AnswerError::Stale);
        }
        self.settled = true;
        Ok(())
    }

    /// Cancels the operation when the question is abandoned explicitly.
    pub fn cancel(&mut self) {
        if !self.settled {
            self.cancellation.cancel();
            self.settled = true;
        }
    }

    /// Whether an answer or explicit cancellation already settled this handle.
    #[must_use]
    pub const fn is_settled(&self) -> bool {
        self.settled
    }
}

impl Drop for PendingAnswer {
    fn drop(&mut self) {
        if !self.settled {
            self.cancellation.cancel();
        }
    }
}

#[cfg(test)]
mod byte_budget_tests;

#[cfg(test)]
#[path = "mcp_events_publication_hole_tests.rs"]
mod publication_hole_tests;

#[cfg(test)]
#[path = "mcp_events_retirement_tests.rs"]
mod retirement_tests;
