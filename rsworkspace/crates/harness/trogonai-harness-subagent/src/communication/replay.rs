//! How far back a record still admits an operation it has not seen.

use crate::operation::{BoundOperationIdentity, OperationIdentityAuthority, OperationIdentitySource};

/// The stretch of one issuer's epochs a record still admits.
///
/// The floor may sit one past the high-water mark, which is what raising it
/// past everything retained means: nothing older than the next epoch gets in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ReplayWindow {
    floor: u64,
    high: u64,
}

impl ReplayWindow {
    /// Reads a window that was written down.
    ///
    /// [`None`] when the floor is further than one past the high-water mark,
    /// which no sequence of admissions and evictions can produce.
    #[must_use]
    pub const fn new(floor: u64, high: u64) -> Option<Self> {
        if floor > high.saturating_add(1) {
            return None;
        }
        Some(Self { floor, high })
    }

    /// The oldest epoch still admitted.
    #[must_use]
    pub const fn floor(self) -> u64 {
        self.floor
    }

    /// The newest epoch admitted so far.
    #[must_use]
    pub const fn high(self) -> u64 {
        self.high
    }

    /// Whether nothing has ever been admitted or evicted through this window.
    #[must_use]
    pub const fn is_pristine(self) -> bool {
        self.floor == 0 && self.high == 0
    }

    /// Whether this epoch is still new enough to go in.
    #[must_use]
    pub const fn admits(self, epoch: u64) -> bool {
        epoch >= self.floor
    }

    /// Whether this epoch is one the window has already seen.
    #[must_use]
    pub const fn reaches(self, epoch: u64) -> bool {
        epoch <= self.high
    }

    /// Records that this epoch went in.
    fn note(&mut self, epoch: u64) {
        if epoch > self.high {
            self.high = epoch;
        }
    }

    /// Records that everything before this epoch is gone.
    ///
    /// A floor may only stand one past what the window has seen, so raising it
    /// past that carries the high-water mark with it. That only happens on a
    /// record whose floor already disagreed with what it held, which is a
    /// record [`crate::communication::Ledger::validate`] refuses.
    fn raise_floor(&mut self, epoch: u64) {
        if epoch > self.floor {
            self.floor = epoch;
        }
        if self.floor > self.high.saturating_add(1) {
            self.high = self.floor - 1;
        }
    }
}

/// What a record will still admit under an operation id.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct OperationReplay {
    closed: bool,
    model: ReplayWindow,
    human: ReplayWindow,
}

impl OperationReplay {
    /// Reads the replay state that was written down.
    ///
    /// [`None`] when a window carries a number while legacy ids are still open:
    /// the numbers are only ever written by admitting a bound id, and admitting
    /// one closes legacy ids in the same step.
    #[must_use]
    pub const fn new(closed: bool, model: ReplayWindow, human: ReplayWindow) -> Option<Self> {
        if !(closed || (model.is_pristine() && human.is_pristine())) {
            return None;
        }
        Some(Self { closed, model, human })
    }

    /// Whether this operation identifier is refused by the closed-id policy.
    #[must_use]
    pub const fn is_closed(self) -> bool {
        self.closed
    }

    /// The window one issuer's epochs are judged against.
    #[must_use]
    pub const fn window(self, source: OperationIdentitySource) -> ReplayWindow {
        match source {
            OperationIdentitySource::Model => self.model,
            OperationIdentitySource::Human => self.human,
        }
    }

    fn window_mut(&mut self, source: OperationIdentitySource) -> &mut ReplayWindow {
        match source {
            OperationIdentitySource::Model => &mut self.model,
            OperationIdentitySource::Human => &mut self.human,
        }
    }

    /// Records that a bound id went in.
    ///
    /// A process-local id is never trusted to move a window, so it only closes
    /// legacy ids.
    pub(super) fn note(&mut self, identity: BoundOperationIdentity) {
        self.closed = true;
        if identity.authority == OperationIdentityAuthority::Manager {
            self.window_mut(identity.source).note(identity.epoch);
        }
    }

    /// Records that everything before this epoch is gone from one issuer.
    pub(super) fn note_evicted(&mut self, source: OperationIdentitySource, epoch: u64) {
        self.window_mut(source).raise_floor(epoch);
    }

    /// Records that an id from before bound ids existed is gone.
    pub(super) fn close(&mut self) {
        self.closed = true;
    }
}
