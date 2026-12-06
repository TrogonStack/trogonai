//! The one line a turn shows in place of its stream while its route is failing.
//!
//! [`crate::route_status`] builds the lines. This is the one that is showing.

use trogonai_harness_types::RouteRecoveryStatus;

use crate::runtime_deps::RouteRecoverySink;

/// What the turn currently has on screen in place of its stream.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RouteRecoveryLine {
    shown: bool,
}

impl RouteRecoveryLine {
    /// Nothing showing yet.
    #[must_use]
    pub const fn new() -> Self {
        Self { shown: false }
    }

    /// Whether a line is on screen.
    #[must_use]
    pub const fn shown(&self) -> bool {
        self.shown
    }

    /// Puts `status` on screen, replacing whatever was there.
    pub async fn show(&mut self, sink: &dyn RouteRecoverySink, status: RouteRecoveryStatus) {
        self.shown = true;
        sink.show(status).await;
    }

    /// Takes the line down, if one is up.
    ///
    /// A turn that never showed anything has nothing to take down, which is
    /// what keeps a turn ending quietly from telling a surface to clear a line
    /// it never drew.
    pub async fn take_down(&mut self, sink: &dyn RouteRecoverySink) {
        if !self.shown {
            return;
        }
        self.shown = false;
        sink.clear().await;
    }
}

#[cfg(test)]
mod tests;
