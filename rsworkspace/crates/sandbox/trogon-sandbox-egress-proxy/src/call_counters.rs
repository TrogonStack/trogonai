//! The counts behind request rules whose action is `allow_up_to`.
//!
//! Each capped rule counts the requests it let through in a fixed window that
//! opens with its first matching request. The count is kept in this process
//! only: the proxy serves one lease, so its counters are that lease's, and a
//! proxy that restarts starts every window afresh. At most one extra window of
//! requests gets through per restart; a shared store would cost a round trip
//! on every capped request instead.
//!
//! A rule is counted by what it says, not by its place in the policy, so a
//! policy replacement that keeps the rule keeps its count, and one that
//! changes the rule, its limit included, starts a new count.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use trogon_sandbox_contract::{CallLimit, RequestRule};

mod constants;
use constants::MAX_COUNTED_RULES;

#[derive(Debug, Default)]
pub struct CallCounters {
    windows: Mutex<HashMap<RequestRule, Window>>,
}

/// The requests counted in a window, and when the window closes.
#[derive(Debug)]
struct Window {
    closes: Instant,
    used: u32,
}

impl CallCounters {
    /// Holds one request's place in `rule`'s current window, or `None` when
    /// the window is spent. The place counts against the limit while it is
    /// held, and is given back unless [`CallSlot::commit`] is called, so a
    /// request a later check refuses does not use up the window.
    pub(crate) fn reserve(self: &Arc<Self>, rule: &RequestRule, limit: CallLimit, now: Instant) -> Option<CallSlot> {
        let mut windows = self.windows.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !windows.contains_key(rule) {
            if windows.len() >= MAX_COUNTED_RULES {
                windows.retain(|_, window| now < window.closes);
            }
            windows.insert(
                rule.clone(),
                Window {
                    closes: now + limit.window(),
                    used: 0,
                },
            );
        }
        let window = windows.get_mut(rule)?;
        if now >= window.closes {
            *window = Window {
                closes: now + limit.window(),
                used: 0,
            };
        }
        if window.used >= limit.maximum() {
            return None;
        }
        window.used += 1;
        Some(CallSlot {
            counters: Arc::clone(self),
            rule: rule.clone(),
            closes: window.closes,
            committed: false,
        })
    }

    fn give_back(&self, rule: &RequestRule, closes: Instant) {
        let mut windows = self.windows.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(window) = windows.get_mut(rule)
            && window.closes == closes
        {
            window.used = window.used.saturating_sub(1);
        }
    }
}

/// A request's place in a capped rule's window, given back when dropped
/// uncommitted. A window that has since closed is left alone.
#[derive(Debug)]
#[must_use = "a slot that is dropped is given back"]
pub(crate) struct CallSlot {
    counters: Arc<CallCounters>,
    rule: RequestRule,
    closes: Instant,
    committed: bool,
}

impl CallSlot {
    /// Keeps the place: the request was let through.
    pub(crate) fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for CallSlot {
    fn drop(&mut self) {
        if !self.committed {
            self.counters.give_back(&self.rule, self.closes);
        }
    }
}

#[cfg(test)]
mod tests;
