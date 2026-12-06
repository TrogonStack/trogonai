//! Pure lifecycle decisions shared by managed shell execution and its observers.
//!
//! Completion deliberately joins two independently arriving facts: process
//! termination and output drainage. Keeping that barrier here prevents callers
//! from publishing a terminal result before all readable output is available.

use crate::command_contract::CommandStatus;

mod constants;
pub use constants::{
    DEFAULT_WAIT_CEILING_MS, DEFAULT_YIELD_TIME_MS, MAX_LIVE_ENTRIES, MAX_TOMBSTONES, MAX_WAIT_CEILING_MS,
    MAX_YIELD_TIME_MS,
};

/// Output transport selected for a managed run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// Output is collected without an interactive terminal.
    Captured,
    /// Output flows through a pseudo-terminal.
    Tty,
}

/// Lifetime the caller requests for a managed run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Persistence {
    /// The run need only survive its current process.
    Process,
    /// The run remains discoverable for the session.
    Session,
}

/// Durable terminal classifications that carry no live authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalState {
    /// The process ended without a preceding stop request.
    Completed,
    /// The process ended after a stop request.
    Stopped,
    /// The backend vanished before completion could be established.
    Lost,
}

/// A managed run's lifecycle, with terminal facts retained in the state itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Publication is reserved while spawn is still in progress.
    Starting,
    /// The process is published and has not received a stop request.
    Running,
    /// A stop was requested but completion still awaits the barrier.
    Stopping,
    /// Process termination and output drainage both completed.
    Completed(CommandStatus),
    /// A stopped run, whose final process status may be unavailable.
    Stopped(Option<CommandStatus>),
    /// The backend disappeared before the completion barrier closed.
    Lost,
}

impl State {
    /// Reports whether later lifecycle events must be absorbed.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        match self {
            Self::Completed(_) | Self::Stopped(_) | Self::Lost => true,
            Self::Starting | Self::Running | Self::Stopping => false,
        }
    }

    /// Reduces a terminal run to durable facts without retaining live authority.
    ///
    /// Pending delivery is rejected first because discarding its reservation
    /// could permit overlapping output delivery after the run is compacted.
    pub const fn to_tombstone(self, delivery: DeliveryState) -> Result<Tombstone, TombstoneError> {
        if delivery.reservation.is_some() {
            return Err(TombstoneError::DeliveryPending);
        }

        let (terminal_state, status) = match self {
            Self::Completed(status) => (TerminalState::Completed, Some(status)),
            Self::Stopped(status) => (TerminalState::Stopped, status),
            Self::Lost => (TerminalState::Lost, None),
            Self::Starting | Self::Running | Self::Stopping => {
                return Err(TombstoneError::NotTerminal);
            }
        };

        Ok(Tombstone {
            terminal_state,
            status,
            delivered_output_end: delivery.committed,
        })
    }
}

/// Facts that may advance one managed lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Spawn succeeded and the child can be published.
    ChildStarted,
    /// A caller requested process termination.
    StopRequested,
    /// The process ended with the supplied status.
    ProcessTerminated(CommandStatus),
    /// All process output became readable.
    OutputDrained,
    /// The owning backend can no longer be reached.
    BackendLost,
}

/// Accumulates the two facts required before completion can be published.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompletionBarrier {
    /// Final process status, whenever it arrives.
    pub status: Option<CommandStatus>,
    /// Whether no unread output remains behind process termination.
    pub output_drained: bool,
}

impl CompletionBarrier {
    /// Accumulates completion facts without making their arrival order significant.
    #[must_use]
    pub const fn observe(mut self, event: Event) -> Self {
        match event {
            Event::ProcessTerminated(status) => self.status = Some(status),
            Event::OutputDrained => self.output_drained = true,
            Event::ChildStarted | Event::StopRequested | Event::BackendLost => {}
        }
        self
    }

    /// Exposes termination only after output has become fully readable.
    #[must_use]
    pub const fn completed_status(self) -> Option<CommandStatus> {
        if self.output_drained { self.status } else { None }
    }
}

/// The lifecycle and barrier produced atomically by one transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transition {
    /// Lifecycle after applying the event.
    pub state: State,
    /// Accumulated completion facts after applying the event.
    pub barrier: CompletionBarrier,
}

/// Applies one lifecycle fact while preserving terminal-state absorption.
#[must_use]
pub fn transition(state: State, barrier: CompletionBarrier, event: Event) -> Transition {
    if state.is_terminal() {
        return Transition { state, barrier };
    }

    let next_barrier = barrier.observe(event);
    if let Some(status) = next_barrier.completed_status() {
        let state = match state {
            State::Stopping => State::Stopped(Some(status)),
            State::Starting | State::Running => State::Completed(status),
            State::Completed(_) | State::Stopped(_) | State::Lost => {
                unreachable!("terminal states returned before barrier evaluation")
            }
        };
        return Transition {
            state,
            barrier: next_barrier,
        };
    }

    let state = match event {
        Event::ChildStarted => match state {
            State::Starting => State::Running,
            State::Running | State::Stopping => state,
            State::Completed(_) | State::Stopped(_) | State::Lost => {
                unreachable!("terminal states returned before event handling")
            }
        },
        Event::StopRequested => match state {
            State::Starting | State::Running | State::Stopping => State::Stopping,
            State::Completed(_) | State::Stopped(_) | State::Lost => {
                unreachable!("terminal states returned before event handling")
            }
        },
        Event::BackendLost => State::Lost,
        Event::ProcessTerminated(_) | Event::OutputDrained => state,
    };

    Transition {
        state,
        barrier: next_barrier,
    }
}

/// Capacity decision made before starting any effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    /// Capacity remains for another live run.
    Admit,
    /// Starting another run would exceed the live-entry bound.
    CapacityExhausted,
}

/// Decides capacity before callers allocate or start a process.
#[must_use]
pub const fn decide_admission(live_count: usize) -> Admission {
    if live_count < MAX_LIVE_ENTRIES {
        Admission::Admit
    } else {
        Admission::CapacityExhausted
    }
}

/// Whether a new run is observed before its first response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presentation {
    /// Wait briefly for a terminal result before returning.
    ObserveInitially,
    /// Return the running state without observing the process.
    ReturnRunning,
}

/// A zero yield window promises not to observe before returning control.
#[must_use]
pub const fn initial_presentation(yield_time_ms: u32) -> Presentation {
    if yield_time_ms == 0 {
        Presentation::ReturnRunning
    } else {
        Presentation::ObserveInitially
    }
}

/// Ownership boundary reached when cancellation arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancellationPoint {
    /// No child process has been created.
    BeforeSpawn,
    /// A child exists but no other owner can discover it.
    AfterSpawnBeforePublication,
    /// The child is published and cancellation affects only this waiter.
    PublishedWait,
}

/// Process effect required to cancel safely at an ownership boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancellationDecision {
    /// No process exists to affect.
    NoProcessEffect,
    /// The unpublished owner must stop and reap its child.
    StopAndJoinUnpublished,
    /// Published process ownership remains while this waiter detaches.
    DetachWaiter,
}

/// Assigns cleanup to the only owner capable of performing it at cancellation.
#[must_use]
pub const fn cancellation_decision(point: CancellationPoint) -> CancellationDecision {
    match point {
        CancellationPoint::BeforeSpawn => CancellationDecision::NoProcessEffect,
        CancellationPoint::AfterSpawnBeforePublication => CancellationDecision::StopAndJoinUnpublished,
        CancellationPoint::PublishedWait => CancellationDecision::DetachWaiter,
    }
}

/// Half-open output extent assigned to one waiter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputRange {
    /// First byte not previously committed.
    pub start: u64,
    /// Observed output end to commit after successful delivery.
    pub end: u64,
}

/// Exclusive claim that prevents concurrent delivery of one output suffix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reservation {
    /// Waiter allowed to settle this claim.
    pub waiter_id: u64,
    /// Output extent protected by the claim.
    pub range: OutputRange,
}

/// Reasons output cannot be reserved before delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrepareDeliveryError {
    /// Another waiter already owns the delivery suffix.
    ExecutionBusy,
    /// The observed end predates output already committed.
    InvalidOutputRange,
}

/// The waiter does not own a currently outstanding reservation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownReservation;

/// Serializes output delivery so overlapping waiters cannot publish duplicates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeliveryState {
    /// End of the output prefix already delivered successfully.
    pub committed: u64,
    /// Exclusive delivery claim currently held by a waiter.
    pub reservation: Option<Reservation>,
}

impl DeliveryState {
    /// Reserves exactly the suffix not yet delivered, before any output effect.
    pub const fn prepare(mut self, waiter_id: u64, observed_end: u64) -> Result<Self, PrepareDeliveryError> {
        if self.reservation.is_some() {
            return Err(PrepareDeliveryError::ExecutionBusy);
        }
        if observed_end < self.committed {
            return Err(PrepareDeliveryError::InvalidOutputRange);
        }
        self.reservation = Some(Reservation {
            waiter_id,
            range: OutputRange {
                start: self.committed,
                end: observed_end,
            },
        });
        Ok(self)
    }

    /// Advances delivery only for the waiter that owns the reservation.
    pub const fn commit(self, waiter_id: u64) -> Result<Self, UnknownReservation> {
        let Some(reservation) = self.reservation else {
            return Err(UnknownReservation);
        };
        if reservation.waiter_id != waiter_id {
            return Err(UnknownReservation);
        }
        Ok(Self {
            committed: reservation.range.end,
            reservation: None,
        })
    }

    /// Releases ownership without advancing, allowing the range to be replayed.
    pub const fn cancel(self, waiter_id: u64) -> Result<Self, UnknownReservation> {
        let Some(reservation) = self.reservation else {
            return Err(UnknownReservation);
        };
        if reservation.waiter_id != waiter_id {
            return Err(UnknownReservation);
        }
        Ok(Self {
            committed: self.committed,
            reservation: None,
        })
    }
}

/// Durable terminal facts retained after live run authority is discarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tombstone {
    /// Terminal classification reached by the run.
    pub terminal_state: TerminalState,
    /// Final process status when the terminal classification carries one.
    pub status: Option<CommandStatus>,
    /// End of the output prefix known to have been delivered.
    pub delivered_output_end: u64,
}

/// Reasons live state cannot yet be compacted to a tombstone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TombstoneError {
    /// The run can still transition.
    NotTerminal,
    /// A waiter still owns output delivery authority.
    DeliveryPending,
}

#[cfg(test)]
mod tests;
