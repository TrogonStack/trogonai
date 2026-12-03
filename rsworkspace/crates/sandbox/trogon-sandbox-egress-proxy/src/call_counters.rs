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
use std::sync::Mutex;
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
    /// Counts one request `rule` matched at `now` against `limit`, and says
    /// whether it fits in the current window. A refused request is not
    /// counted.
    pub(crate) fn admit(&self, rule: &RequestRule, limit: CallLimit, now: Instant) -> bool {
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
        let Some(window) = windows.get_mut(rule) else {
            return false;
        };
        if now >= window.closes {
            *window = Window {
                closes: now + limit.window(),
                used: 0,
            };
        }
        if window.used >= limit.maximum() {
            return false;
        }
        window.used += 1;
        true
    }
}

#[cfg(test)]
mod tests;
