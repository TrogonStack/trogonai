//! The one line a surface shows when a turn has stopped making progress.
//!
//! The difference between them is how they end. A route that comes back says so
//! and then takes itself down, because a person who is reading again does not
//! need to be told what already stopped happening. An access answer stays until
//! something clears it, because nothing about it resolves on a timer.

mod constants;
pub use constants::RECOVERED_STATUS_VISIBLE;

use std::time::Duration;

use trogonai_harness_types::{
    Attempt, ModelRecoveryAction, ModelRecoveryRequiredAction, RouteRecoveryKind, RouteRecoveryStatus,
    RouteRecoveryStatusTone, UnixMillis,
};

use crate::tool_activity::{ActivityProjection, Tone};

/// What the row is currently saying, if anything.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Notice {
    /// A provider route the turn is recovering.
    RouteRecovery {
        /// Where the turn stands with its route.
        status: RouteRecoveryStatus,
        /// The line to show.
        label: String,
        /// How it should read.
        tone: Tone,
        /// When the line takes itself down, which only a recovered route does.
        expires_at: Option<UnixMillis>,
    },
    /// What the provider said about access.
    Api {
        /// The line to show.
        label: String,
        /// How it should read.
        tone: Tone,
    },
}

/// The row's contents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    notice: Option<Notice>,
}

impl State {
    /// A row with nothing to say.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// What to draw, or `None` when there is nothing to say.
    #[must_use]
    pub fn projection(&self) -> Option<ActivityProjection> {
        match &self.notice {
            None => None,
            Some(Notice::RouteRecovery { label, tone, .. } | Notice::Api { label, tone }) => {
                Some(ActivityProjection::turn_thinking(label.clone(), *tone))
            }
        }
    }

    /// Says where a turn stands with its provider route.
    pub fn set_route_recovery(&mut self, status: &RouteRecoveryStatus, now: UnixMillis) {
        let expires_at = if status.is_recovered() {
            now.plus(RECOVERED_STATUS_VISIBLE)
        } else {
            None
        };
        self.notice = Some(Notice::RouteRecovery {
            status: status.clone(),
            label: route_recovery_label(status),
            tone: recovery_tone(status),
            expires_at,
        });
    }

    /// Rewrites a retry countdown when its deadline has moved closer.
    ///
    /// Answers whether the line changed. Only an auto-retry with a monotonic
    /// deadline counts down; everything else is already saying what it will say.
    pub fn refresh_route_recovery(&mut self, now: Duration) -> bool {
        let Some(Notice::RouteRecovery { status, label, .. }) = &mut self.notice else {
            return false;
        };
        let RouteRecoveryKind::AutoRetry(retry) = &status.kind else {
            return false;
        };
        let Some(deadline) = retry.deadline else {
            return false;
        };
        let next_label = route_recovery_label_at(status, now, deadline);
        if *label == next_label {
            return false;
        }
        *label = next_label;
        if let RouteRecoveryKind::AutoRetry(progress) = &mut status.kind {
            progress.delay = remaining_retry_delay(now, deadline);
        }
        true
    }

    /// Says what the provider answered about access.
    pub fn set_api(&mut self, label: impl Into<String>, tone: Tone) {
        self.notice = Some(Notice::Api {
            label: label.into(),
            tone,
        });
    }

    /// Takes down a route line, whatever it said. Answers whether there was one.
    pub fn clear_route_recovery(&mut self) -> bool {
        self.clear_if(|notice| matches!(notice, Notice::RouteRecovery { .. }))
    }

    /// Takes down a route line that had come back, leaving one that has not.
    pub fn clear_recovered_route(&mut self) -> bool {
        self.clear_if(|notice| {
            matches!(
                notice,
                Notice::RouteRecovery {
                    expires_at: Some(_),
                    ..
                }
            )
        })
    }

    /// Takes down whatever the row says. Answers whether it said anything.
    pub fn clear(&mut self) -> bool {
        self.notice.take().is_some()
    }

    /// Takes down whatever the row says, without answering for it.
    pub fn reset(&mut self) {
        self.notice = None;
    }

    /// Takes down a line whose time is up. Answers whether one was taken down.
    ///
    /// Only a recovered route has a time; an access answer is never expired by
    /// the clock, because nothing about it changes on its own.
    pub fn expire_transient(&mut self, now: UnixMillis) -> bool {
        self.clear_if(|notice| match notice {
            Notice::RouteRecovery {
                expires_at: Some(expires_at),
                ..
            } => now >= *expires_at,
            Notice::RouteRecovery { .. } | Notice::Api { .. } => false,
        })
    }

    fn clear_if(&mut self, should_clear: impl Fn(&Notice) -> bool) -> bool {
        if self.notice.as_ref().is_some_and(should_clear) {
            self.notice = None;
            return true;
        }
        false
    }
}

/// The status line, plus the control the person needs to act on it.
///
/// A person reading that recovery has paused still has to be told how to pick it
/// back up, and the answer is not the same for every reason it paused.
fn recovery_tone(status: &RouteRecoveryStatus) -> Tone {
    match status.tone() {
        RouteRecoveryStatusTone::Warning => Tone::Warning,
        RouteRecoveryStatusTone::Success => Tone::Success,
        RouteRecoveryStatusTone::Danger => Tone::Danger,
    }
}

fn route_recovery_label(status: &RouteRecoveryStatus) -> String {
    if status.is_recovered() {
        return recovered_label(status);
    }
    route_recovery_label_with_hints(status)
}

fn route_recovery_label_at(status: &RouteRecoveryStatus, now: Duration, deadline: Duration) -> String {
    let projected = projected_retry_status(status, now, deadline);
    route_recovery_label_with_hints(&projected)
}

fn route_recovery_label_with_hints(status: &RouteRecoveryStatus) -> String {
    let hint = match recovery_action(status) {
        Some(ModelRecoveryAction::WaitingForConnectivity) => Some("esc to pause"),
        Some(ModelRecoveryAction::Paused) => match status.required_action {
            ModelRecoveryRequiredAction::ContinueLater => Some("send a new message when you're ready"),
            ModelRecoveryRequiredAction::InspectUncertainTool => Some("reopen the session to continue"),
            ModelRecoveryRequiredAction::ChangeRequest => Some("change the request to continue"),
            ModelRecoveryRequiredAction::SurfaceStall => Some("the response kept failing at the same point"),
            ModelRecoveryRequiredAction::None => None,
        },
        _ => None,
    };

    match hint {
        None => status.label(),
        Some(hint) => format!("{} · {hint}", status.label()),
    }
}

fn projected_retry_status(status: &RouteRecoveryStatus, now: Duration, deadline: Duration) -> RouteRecoveryStatus {
    let RouteRecoveryKind::AutoRetry(_) = &status.kind else {
        return status.clone();
    };
    let mut projected = status.clone();
    if let RouteRecoveryKind::AutoRetry(retry) = &mut projected.kind {
        retry.delay = remaining_retry_delay(now, deadline);
    }
    projected
}

fn remaining_retry_delay(now: Duration, deadline: Duration) -> Duration {
    if now < deadline {
        let remaining = deadline.saturating_sub(now);
        let seconds = remaining.as_secs();
        let subsecond = remaining.subsec_nanos();
        Duration::from_secs(if subsecond > 0 { seconds + 1 } else { seconds })
    } else {
        Duration::ZERO
    }
}

/// What the runtime is doing about the route, for the states that are doing something.
fn recovery_action(status: &RouteRecoveryStatus) -> Option<ModelRecoveryAction> {
    match &status.kind {
        RouteRecoveryKind::AutoRetry(progress) => Some(progress.action),
        RouteRecoveryKind::TerminalProviderError(_) => Some(ModelRecoveryAction::Paused),
        RouteRecoveryKind::AutoRecovered { .. }
        | RouteRecoveryKind::ManualRetryWithoutFast { .. }
        | RouteRecoveryKind::ManualRecoveredWithoutFast
        | RouteRecoveryKind::Unsafe { .. }
        | RouteRecoveryKind::ContentFilter { .. } => None,
    }
}

/// The line for a route that came back.
///
/// Shorter than the line the status writes for itself: what matters now is that
/// the turn is running, not the reason it stopped.
fn recovered_label(status: &RouteRecoveryStatus) -> String {
    match &status.kind {
        RouteRecoveryKind::AutoRecovered { attempt } => match counted_attempt(*attempt) {
            Some(attempt) => format!("✓ recovered · attempt {}", attempt.number()),
            None => "✓ recovered".to_owned(),
        },
        RouteRecoveryKind::ManualRecoveredWithoutFast => "✓ recovered · Fast disabled".to_owned(),
        _ => status.label(),
    }
}

/// An attempt worth reporting, which is one that counts something.
fn counted_attempt(attempt: Attempt) -> Option<Attempt> {
    if attempt.number() > 0 {
        return Some(attempt);
    }
    None
}

#[cfg(test)]
mod tests;
