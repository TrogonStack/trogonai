//! Proposed provider contract for an isolated, single-attempt order.
//! The caller supplies a trusted provider key and advances the logical clock
//! before processing callbacks at a new tick. No request is dispatched here.
//! Persist steps and deduplicate outbound work by (order, attempt, operation)
//! before using this in a durable worker.

use std::num::NonZeroU64;

use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use trogon_decider::evaluate_decision;

use crate::{Command, Event, Payment, State};

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("could not allocate a provider request identifier")]
    Identity,
    #[error("invalid payment terms")]
    Terms,
    #[error("invalid clock or deadline")]
    Clock,
    #[error("unauthenticated callback")]
    Authentication,
    #[error("invalid provider contract")]
    Contract,
    #[error("callback does not match this payment attempt")]
    Correlation,
    #[error("duplicate, contradictory or out-of-order payment message")]
    Unexpected,
    #[error("payment decision does not match the provider protocol")]
    Decision,
}

/// Provider I/O is intentionally outside this checkout slice.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("provider dispatch is not implemented")]
pub struct DispatchUnavailable;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Terms {
    order: String,
    attempt: String,
    amount_minor: NonZeroU64,
    currency: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
enum Operation {
    #[serde(rename = "checkout.authorize.v1")]
    Authorize,
    #[serde(rename = "checkout.capture.v1")]
    Capture,
}

#[derive(Debug, Serialize)]
pub struct Request {
    operation: Operation,
    request_id: String,
    payment: Terms,
    deadline: u64,
}

#[derive(Debug, Serialize, Deserialize)]
enum ResultKind {
    #[serde(rename = "checkout.authorized.v1")]
    Authorized,
    #[serde(rename = "checkout.declined.v1")]
    Declined,
    #[serde(rename = "checkout.captured.v1")]
    Captured,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Callback {
    result: ResultKind,
    request_id: String,
    payment: Terms,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Phase {
    Authorizing { deadline: u64 },
    ReconcileAuthorization,
    AwaitCapture,
    Capturing { deadline: u64 },
    ReconcileCapture,
    Done,
}

pub struct Process {
    request_id: String,
    payment: Terms,
    key: VerifyingKey,
    now: u64,
    phase: Phase,
    state: State,
}

impl Request {
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    /// The domain creates a request but does not perform external I/O.
    pub fn dispatch(&self) -> Result<(), DispatchUnavailable> {
        let _ = self;
        Err(DispatchUnavailable)
    }
}

fn request_id() -> Result<String, Error> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| Error::Identity)?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

fn token(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

impl Process {
    pub fn start(
        order: &str,
        attempt: &str,
        amount_minor: NonZeroU64,
        currency: &str,
        key: VerifyingKey,
        now: u64,
        window: NonZeroU64,
    ) -> Result<(Self, Event, Request), Error> {
        if !token(order)
            || !token(attempt)
            || currency.len() != 3
            || !currency.bytes().all(|c| c.is_ascii_uppercase())
        {
            return Err(Error::Terms);
        }
        let deadline = now.checked_add(window.get()).ok_or(Error::Clock)?;
        let payment = Terms {
            order: order.to_owned(),
            attempt: attempt.to_owned(),
            amount_minor,
            currency: currency.to_owned(),
        };
        let mut process = Self {
            request_id: request_id()?,
            payment,
            key,
            now,
            state: State::default(),
            phase: Phase::Authorizing { deadline },
        };
        let requested = process.apply(Command::Request)?;
        let request = process.request(Operation::Authorize, deadline);
        Ok((process, requested, request))
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    fn request(&self, operation: Operation, deadline: u64) -> Request {
        Request {
            operation,
            request_id: self.request_id.clone(),
            payment: self.payment.clone(),
            deadline,
        }
    }

    fn apply(&mut self, command: Command) -> Result<Event, Error> {
        let payment = Payment {
            order: self.payment.order.clone(),
            command,
        };
        let (state, events) =
            evaluate_decision(self.state, &payment).map_err(|_| Error::Decision)?;
        let [event] = events.as_slice() else {
            return Err(Error::Decision);
        };
        self.state = state;
        Ok(*event)
    }

    pub fn advance_to(&mut self, tick: u64) -> Result<Option<Event>, Error> {
        if tick < self.now {
            return Err(Error::Clock);
        }
        let mut event = None;
        match self.phase {
            Phase::Authorizing { deadline } if tick >= deadline => {
                event = Some(self.apply(Command::Timeout)?);
                self.phase = Phase::ReconcileAuthorization;
            }
            Phase::Capturing { deadline } if tick >= deadline => {
                self.phase = Phase::ReconcileCapture
            }
            _ => {}
        }
        self.now = tick;
        Ok(event)
    }

    pub fn request_capture(&mut self, window: NonZeroU64) -> Result<Request, Error> {
        if self.phase != Phase::AwaitCapture {
            return Err(Error::Unexpected);
        }
        let deadline = self.now.checked_add(window.get()).ok_or(Error::Clock)?;
        let next = request_id()?;
        if next == self.request_id {
            return Err(Error::Identity);
        }
        self.request_id = next;
        self.phase = Phase::Capturing { deadline };
        Ok(self.request(Operation::Capture, deadline))
    }

    /// Verify the detached signature on the exact compact JSON encoding before
    /// interpreting the message. The contract fixes field order and spellings.
    pub fn callback(&mut self, body: &[u8], signature: &Signature) -> Result<Event, Error> {
        if body.len() > 512 {
            return Err(Error::Contract);
        }
        self.key
            .verify_strict(body, signature)
            .map_err(|_| Error::Authentication)?;
        let reply: Callback = serde_json::from_slice(body).map_err(|_| Error::Contract)?;
        if serde_json::to_vec(&reply).map_err(|_| Error::Contract)? != body {
            return Err(Error::Contract);
        }
        if reply.payment != self.payment || reply.request_id != self.request_id {
            return Err(Error::Correlation);
        }
        let (command, phase) = match (self.phase, reply.result) {
            (Phase::Authorizing { .. } | Phase::ReconcileAuthorization, ResultKind::Authorized) => {
                (Command::Authorize, Phase::AwaitCapture)
            }
            (Phase::Authorizing { .. } | Phase::ReconcileAuthorization, ResultKind::Declined) => {
                (Command::Decline, Phase::Done)
            }
            (Phase::Capturing { .. } | Phase::ReconcileCapture, ResultKind::Captured) => {
                (Command::Capture, Phase::Done)
            }
            _ => return Err(Error::Unexpected),
        };
        let event = self.apply(command)?;
        self.phase = phase;
        Ok(event)
    }
}
