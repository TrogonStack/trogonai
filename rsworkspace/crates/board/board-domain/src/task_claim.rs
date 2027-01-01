use trogon_decider::{Active, Decider, Decision, Events, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogonai_board_coordination_proto::tasks::v1::{
    __buffa::oneof::task_claim_event::Event, ClaimOpened, ClaimPinned, TaskClaimEvent,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub enum TaskClaimState {
    #[default]
    Empty,
    Idle {
        request: ClaimOpened,
        last_attempt: u64,
    },
    Pinned {
        request: ClaimOpened,
        pin: ClaimPinned,
    },
    Won(TaskClaimWinner),
}

/// The request that won the claim and the task it pinned.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskClaimWinner {
    pub request: ClaimOpened,
    pub pin: ClaimPinned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskClaimTerminalReason {
    Won,
}

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum ClaimError {
    #[error("claim idempotency key reused for different request")]
    KeyConflict,
    #[error("claim transition already applied")]
    AlreadyApplied,
    #[error("invalid claim transition")]
    InvalidTransition,
}

impl Evolve<TaskClaimEvent> for TaskClaimState {
    type Error = ClaimError;

    fn evolve(self, event: &TaskClaimEvent) -> Result<Self, Self::Error> {
        let event = event.event.as_ref().ok_or(ClaimError::InvalidTransition)?;
        self.check(event).map_err(|_| ClaimError::InvalidTransition)?;
        match (self, event) {
            (Self::Empty, Event::Opened(request)) => Ok(Self::Idle {
                request: request.as_ref().clone(),
                last_attempt: 0,
            }),
            (Self::Idle { request, .. }, Event::Pinned(pin)) => Ok(Self::Pinned {
                request,
                pin: pin.as_ref().clone(),
            }),
            (Self::Pinned { request, pin }, Event::Missed(_)) => Ok(Self::Idle {
                request,
                last_attempt: pin.attempt,
            }),
            (Self::Pinned { request, pin }, Event::Won(_)) => Ok(Self::Won(TaskClaimWinner { request, pin })),
            _ => Err(ClaimError::InvalidTransition),
        }
    }
}

impl Terminal for TaskClaimState {
    type Reason = TaskClaimTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        match state.into_state() {
            Self::Won(_) => Some(TaskClaimTerminalReason::Won),
            _ => None,
        }
    }
}

pub struct TaskClaimCommand {
    pub subject_id: String,
    pub transition: Event,
}

impl Decider for TaskClaimCommand {
    type StreamId = str;
    type State = TaskClaimState;
    type Event = TaskClaimEvent;
    type DecideError = ClaimError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.subject_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, ClaimError> {
        state.check(&command.transition)?;
        Ok(Decision::event(TaskClaimEvent {
            event: Some(command.transition.clone()),
        }))
    }
}

impl TaskClaimState {
    fn check_opening(&self, candidate: &ClaimOpened) -> Result<(), ClaimError> {
        match self {
            Self::Empty => Ok(()),
            Self::Idle { request, .. } | Self::Pinned { request, .. } if request == candidate => {
                Err(ClaimError::AlreadyApplied)
            }
            Self::Idle { .. } | Self::Pinned { .. } => Err(ClaimError::KeyConflict),
            Self::Won(_) => Err(ClaimError::InvalidTransition),
        }
    }

    fn check(&self, transition: &Event) -> Result<(), ClaimError> {
        match (self, transition) {
            (_, Event::Opened(request)) => self.check_opening(request),
            (Self::Idle { last_attempt, .. }, Event::Pinned(pin))
                if last_attempt.checked_add(1) == Some(pin.attempt) =>
            {
                Ok(())
            }
            (Self::Pinned { pin, .. }, Event::Pinned(candidate)) if pin == candidate.as_ref() => {
                Err(ClaimError::AlreadyApplied)
            }
            (Self::Pinned { pin, .. }, Event::Missed(miss)) if pin.attempt == miss.attempt => Ok(()),
            (Self::Pinned { pin, .. }, Event::Won(win)) if pin.attempt == win.attempt && pin.thread == win.thread => {
                Ok(())
            }
            _ => Err(ClaimError::InvalidTransition),
        }
    }
}

pub struct OpenTaskClaim {
    subject_id: String,
    request: ClaimOpened,
    candidate: Option<ClaimPinned>,
}

impl OpenTaskClaim {
    pub fn new(subject_id: String, request: ClaimOpened, candidate: Option<ClaimPinned>) -> Result<Self, ClaimError> {
        if candidate.as_ref().is_some_and(|pin| pin.attempt != 1) {
            return Err(ClaimError::InvalidTransition);
        }
        Ok(Self {
            subject_id,
            request,
            candidate,
        })
    }

    pub fn matches_request(&self, winner: &TaskClaimWinner) -> bool {
        self.request == winner.request
    }
}

impl Decider for OpenTaskClaim {
    type StreamId = str;
    type State = TaskClaimState;
    type Event = TaskClaimEvent;
    type DecideError = ClaimError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.subject_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, ClaimError> {
        state.check_opening(&command.request)?;
        let opening = TaskClaimEvent {
            event: Some(command.request.clone().into()),
        };
        let Some(pin) = &command.candidate else {
            return Ok(Decision::event(opening));
        };
        let events = vec![TaskClaimEvent {
            event: Some(pin.clone().into()),
        }];
        Ok(Decision::events(Events::from_first(opening, events)))
    }
}

#[cfg(test)]
mod tests;
