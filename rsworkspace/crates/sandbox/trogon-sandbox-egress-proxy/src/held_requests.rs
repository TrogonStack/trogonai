//! Requests a decider asked the proxy to hold while it makes up its mind,
//! and the verdicts that later release or refuse them.
//!
//! A hold is reserved before the decider is asked, so a verdict that arrives
//! the moment the decider answers `hold` still finds its request. Holds are
//! bounded in number, in the body bytes they keep in memory and in time: a
//! request whose verdict has not come when its ticket expires is refused.
//! A verdict settles only the one request it names; it cannot change policy.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use futures_util::StreamExt as _;
use rand_core::{OsRng, RngCore};
use tokio::sync::oneshot;
use tracing::warn;
use trogon_sandbox_contract::{HeldVerdictReply, HoldId, LeaseId, RequestDecideResponse};
use trogon_sandbox_protocol::subjects::{egress_held_verdicts, parse_egress_held_verdict};

use crate::constants::MAX_REPLY_FRAME;

mod constants;
mod hold;
mod hold_limits;
mod hold_limits_error;
mod waiting;

pub use constants::{DEFAULT_HOLD_TIMEOUT, DEFAULT_MAX_HELD, DEFAULT_MAX_HELD_BYTES, MAX_HOLD_TIMEOUT};
use constants::{HOLD_ID_BYTES, MALFORMED_VERDICT_REASON};
pub(crate) use hold::Hold;
pub use hold_limits::HoldLimits;
pub use hold_limits_error::HoldLimitsError;
use waiting::Waiting;

/// The requests one lease's proxy holds.
pub struct HeldRequests {
    lease: LeaseId,
    limits: HoldLimits,
    waiting: Mutex<HashMap<HoldId, Waiting>>,
}

impl std::fmt::Debug for HeldRequests {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HeldRequests")
            .field("lease", &self.lease)
            .field("limits", &self.limits)
            .field("held", &self.held())
            .finish()
    }
}

impl HeldRequests {
    pub fn new(lease: LeaseId, limits: HoldLimits) -> Self {
        Self {
            lease,
            limits,
            waiting: Mutex::new(HashMap::new()),
        }
    }

    /// How many holds are reserved or waiting.
    pub fn held(&self) -> usize {
        self.waiting().len()
    }

    /// Settles the request held under `id` with `verdict`. A verdict for a
    /// request no longer held changes nothing.
    pub fn release(&self, id: &HoldId, verdict: RequestDecideResponse) -> HeldVerdictReply {
        let Some(waiting) = self.waiting().remove(id) else {
            return HeldVerdictReply::Unknown;
        };
        match waiting.verdict.send(verdict) {
            Ok(()) => HeldVerdictReply::Applied,
            Err(_) => HeldVerdictReply::Unknown,
        }
    }

    /// Reserves a hold, unless [`HoldLimits::max_held`] are taken already.
    pub(crate) fn reserve(self: &Arc<Self>) -> Option<Hold> {
        let mut waiting = self.waiting();
        if waiting.len() >= self.limits.max_held() {
            return None;
        }
        let id = fresh_id()?;
        let (verdict, settled) = oneshot::channel();
        waiting.insert(id.clone(), Waiting { verdict, bytes: 0 });
        Some(Hold::new(Arc::clone(self), id, settled))
    }

    /// Counts `bytes` of body held in memory against the hold `id`, unless
    /// that would take every hold together past [`HoldLimits::max_held_bytes`].
    /// A hold already settled keeps nothing: its verdict is waiting for it.
    fn keep_bytes(&self, id: &HoldId, bytes: usize) -> bool {
        let mut waiting = self.waiting();
        let others: usize = waiting
            .iter()
            .filter(|(held, _)| *held != id)
            .map(|(_, waiting)| waiting.bytes)
            .sum();
        let Some(entry) = waiting.get_mut(id) else {
            return true;
        };
        if others.saturating_add(bytes) > self.limits.max_held_bytes() {
            return false;
        }
        entry.bytes = bytes;
        true
    }

    fn forget(&self, id: &HoldId) {
        self.waiting().remove(id);
    }

    fn waiting(&self) -> MutexGuard<'_, HashMap<HoldId, Waiting>> {
        self.waiting.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Subscribes to [`egress_held_verdicts`] for this lease and takes the
    /// verdicts sent there until the subscription ends, answering each one
    /// sent as a request with a [`HeldVerdictReply`]. A verdict published with
    /// no reply subject still settles its request, unanswered. A verdict that
    /// does not parse refuses the request it names. Returns once the
    /// subscription is in place.
    pub async fn serve_nats(
        self: Arc<Self>,
        client: async_nats::Client,
    ) -> Result<tokio::task::JoinHandle<()>, async_nats::SubscribeError> {
        let mut verdicts = client.subscribe(egress_held_verdicts(&self.lease)).await?;
        Ok(tokio::spawn(async move {
            while let Some(message) = verdicts.next().await {
                let Some((lease, id)) = parse_egress_held_verdict(&message.subject) else {
                    continue;
                };
                if lease != self.lease {
                    continue;
                }
                let reply = self.settle(&id, &message.payload);
                let Some(reply_to) = message.reply else {
                    continue;
                };
                match serde_json::to_vec(&reply) {
                    Ok(answer) => {
                        if let Err(err) = client.publish(reply_to, answer.into()).await {
                            warn!(error = %err, "could not answer a held verdict");
                        }
                    }
                    Err(err) => warn!(error = %err, "could not encode the held verdict reply"),
                }
            }
        }))
    }

    /// Settles the request held under `id` with the verdict in `payload`,
    /// refusing it when the verdict does not parse.
    fn settle(&self, id: &HoldId, payload: &[u8]) -> HeldVerdictReply {
        match parsed(payload) {
            Some(verdict) => self.release(id, verdict),
            None => match self.release(id, malformed()) {
                HeldVerdictReply::Applied => HeldVerdictReply::Malformed,
                other => other,
            },
        }
    }
}

fn parsed(payload: &[u8]) -> Option<RequestDecideResponse> {
    if payload.len() > MAX_REPLY_FRAME {
        return None;
    }
    serde_json::from_slice(payload).ok()
}

/// What a verdict that does not parse settles: the request is refused.
fn malformed() -> RequestDecideResponse {
    RequestDecideResponse::Deny {
        status: 503,
        reason: Some(MALFORMED_VERDICT_REASON.to_string()),
    }
}

fn fresh_id() -> Option<HoldId> {
    let mut bytes = [0u8; HOLD_ID_BYTES];
    OsRng.fill_bytes(&mut bytes);
    HoldId::new(hex::encode(bytes)).ok()
}

#[cfg(test)]
mod tests;
