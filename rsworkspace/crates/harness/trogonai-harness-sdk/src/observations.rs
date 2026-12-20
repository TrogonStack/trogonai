use std::cell::{Cell, RefCell};
use std::io::{self, Write};

use trogonai_harness_acp::embedding::CancellationHandle;
use trogonai_harness_output::session_event::{EventJournal, SessionObserver};
use trogonai_harness_types::TurnId;

use crate::constants::{MAX_BYTES, MAX_EVENTS};
use crate::{
    CommandReceipt, Error, EventEnvelope, EventSequence, PermissionAnswer, PermissionResponseError, ProviderFailure,
    SessionEvent, SessionId, StopReason, TextOrigin, TurnOutcome, TurnTokens,
};

struct State {
    journal: EventJournal,
    bytes: usize,
    failed: bool,
    stop: Option<Result<StopReason, ProviderFailure>>,
    invocation_start: EventSequence,
}

pub(crate) struct Observations {
    id: SessionId,
    state: RefCell<State>,
    cancel: RefCell<Option<CancellationHandle>>,
    error_delivered: Cell<bool>,
}

impl Observations {
    pub(crate) fn new(id: SessionId) -> Self {
        Self {
            state: RefCell::new(State {
                journal: EventJournal::new(id.clone()),
                bytes: 0,
                failed: false,
                stop: None,
                invocation_start: EventSequence::default(),
            }),
            id,
            cancel: RefCell::new(None),
            error_delivered: Cell::new(false),
        }
    }

    pub(crate) fn bind_cancel(&self, cancel: CancellationHandle) {
        *self.cancel.borrow_mut() = Some(cancel);
    }

    pub(crate) fn begin(&self) -> EventSequence {
        let cursor = self.cursor();
        let mut state = self.state.borrow_mut();
        state.stop = None;
        state.invocation_start = cursor;
        cursor
    }

    pub(crate) fn validate_permission(&self, answer: &PermissionAnswer) -> Result<(), Error> {
        let state = self.state.borrow();
        if state.failed {
            return Err(Error::ObservationLimit);
        }
        let events = state
            .journal
            .events_after(Some(state.invocation_start))
            .map_err(|_| PermissionResponseError::NotPending)?;
        for envelope in events {
            if let SessionEvent::PermissionRequested {
                request_id,
                call_id,
                tool_name,
                arguments_json,
                ..
            } = &envelope.event
                && *request_id == answer.request_id
            {
                return if *call_id == answer.call_id
                    && *tool_name == answer.tool_name
                    && *arguments_json == answer.arguments_json
                {
                    Ok(())
                } else {
                    Err(PermissionResponseError::QuestionMismatch.into())
                };
            }
        }
        Err(PermissionResponseError::NotPending.into())
    }

    pub(crate) fn cursor(&self) -> EventSequence {
        self.state
            .borrow()
            .journal
            .events_after(None)
            // Replaying from the start never names a cursor ahead of the journal.
            .unwrap_or_default()
            .last()
            .map_or(EventSequence::default(), |event| event.seq)
    }

    pub(crate) fn terminal(&self, stop: Result<StopReason, ProviderFailure>) {
        self.state.borrow_mut().stop = Some(stop);
    }

    /// How the provider failed the latest invocation, if that is what ended it.
    pub(crate) fn provider_failure(&self) -> Option<ProviderFailure> {
        self.state.borrow().stop.and_then(Result::err)
    }

    pub(crate) fn failed(&self) -> bool {
        self.state.borrow().failed
    }

    pub(crate) fn take_error(&self) -> bool {
        self.failed() && !self.error_delivered.replace(true)
    }

    pub(crate) fn next(&self, after: EventSequence) -> Option<EventEnvelope> {
        self.state
            .borrow()
            .journal
            .events_after(Some(after))
            .ok()?
            .first()
            .cloned()
    }

    pub(crate) fn outcome(&self, after: EventSequence, receipt: CommandReceipt) -> Result<TurnOutcome, Error> {
        let state = self.state.borrow();
        if state.failed {
            return Err(Error::ObservationLimit);
        }
        let events = state
            .journal
            .events_after(Some(after))
            .map_err(|_| Error::OutcomeUnavailable)?;
        let mut text = String::new();
        let mut tokens = TurnTokens::default();
        let mut terminal = None;
        for event in events {
            match &event.event {
                SessionEvent::TextChunk {
                    origin: TextOrigin::Assistant,
                    text: chunk,
                } => text.push_str(chunk),
                SessionEvent::TokenUsage { tokens: current } => tokens = *current,
                SessionEvent::TurnFinished { outcome } => terminal = Some(*outcome),
                _ => {}
            }
        }
        Ok(TurnOutcome {
            receipt,
            outcome: terminal.ok_or(Error::OutcomeUnavailable)?,
            stop_reason: state.stop.ok_or(Error::OutcomeUnavailable)?.map_err(Error::Provider)?,
            text,
            tokens,
            after_sequence: events.last().map_or(after, |event| event.seq),
        })
    }
}

impl SessionObserver for Observations {
    fn observe(&self, session_id: &SessionId, turn_id: TurnId, event: SessionEvent) {
        let failed = {
            let mut state = self.state.borrow_mut();
            if state.failed {
                return;
            }
            // Replaying from the start never names a cursor ahead of the journal.
            let held = state.journal.events_after(None).unwrap_or_default();
            let sequence = held.last().map_or(0, |last| last.seq.get()).checked_add(1);
            if session_id == &self.id
                && held.len() < MAX_EVENTS
                && let Some(sequence) = sequence
            {
                let envelope = EventEnvelope {
                    protocol_version: trogonai_harness_output::session_event::PROTOCOL_VERSION,
                    seq: EventSequence::new(sequence),
                    session_id: session_id.clone(),
                    turn_id,
                    event,
                };
                let mut size = EncodedSize {
                    used: 0,
                    limit: MAX_BYTES.saturating_sub(state.bytes),
                };
                if serde_json::to_writer(&mut size, &envelope).is_err()
                    || state.journal.append(turn_id, envelope.event).is_err()
                {
                    state.failed = true;
                } else {
                    state.bytes += size.used;
                }
            } else {
                state.failed = true;
            }
            state.failed
        };
        if failed && let Some(cancel) = self.cancel.borrow().as_ref() {
            cancel.close();
        }
    }
}

struct EncodedSize {
    used: usize,
    limit: usize,
}

impl Write for EncodedSize {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.used) {
            return Err(io::Error::other("observation retention limit"));
        }
        self.used += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
