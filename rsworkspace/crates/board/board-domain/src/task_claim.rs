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
pub enum TaskClaimOutcome {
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
        match (self, event.event.as_ref()) {
            (Self::Empty, Some(Event::Opened(request))) => Ok(Self::Idle {
                request: request.as_ref().clone(),
                last_attempt: 0,
            }),
            (Self::Idle { request, last_attempt }, Some(Event::Pinned(pin)))
                if last_attempt.checked_add(1) == Some(pin.attempt) =>
            {
                Ok(Self::Pinned {
                    request,
                    pin: pin.as_ref().clone(),
                })
            }
            (Self::Pinned { request, pin }, Some(Event::Missed(miss))) if pin.attempt == miss.attempt => {
                Ok(Self::Idle {
                    request,
                    last_attempt: pin.attempt,
                })
            }
            (Self::Pinned { request, pin }, Some(Event::Won(win)))
                if pin.attempt == win.attempt && pin.thread == win.thread =>
            {
                Ok(Self::Won(TaskClaimWinner { request, pin }))
            }
            _ => Err(ClaimError::InvalidTransition),
        }
    }
}

impl Terminal for TaskClaimState {
    type Outcome = TaskClaimOutcome;

    fn terminal_outcome(state: TerminalCheck<Self>) -> Option<Self::Outcome> {
        match state.into_state() {
            Self::Won(_) => Some(TaskClaimOutcome::Won),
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
        Ok(Decision::event(state.transition(&command.transition)?))
    }
}

impl TaskClaimState {
    fn transition(&self, transition: &Event) -> Result<TaskClaimEvent, ClaimError> {
        match (self, transition) {
            (
                TaskClaimState::Idle { request, .. } | TaskClaimState::Pinned { request, .. },
                Event::Opened(candidate),
            ) => {
                return Err(if request == candidate.as_ref() {
                    ClaimError::AlreadyApplied
                } else {
                    ClaimError::KeyConflict
                });
            }
            (TaskClaimState::Pinned { pin, .. }, Event::Pinned(candidate)) if pin == candidate.as_ref() => {
                return Err(ClaimError::AlreadyApplied);
            }
            _ => {}
        }
        let event = TaskClaimEvent {
            event: Some(transition.clone()),
        };
        self.clone().evolve(&event)?;
        Ok(event)
    }
}

#[cfg(test)]
mod tests;

pub struct OpenTaskClaim {
    pub subject_id: String,
    pub request: ClaimOpened,
    pub candidate: Option<ClaimPinned>,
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
        let opening = state.transition(&command.request.clone().into())?;
        let Some(pin) = &command.candidate else {
            return Ok(Decision::event(opening));
        };
        if pin.attempt != 1 {
            return Err(ClaimError::InvalidTransition);
        }
        let events = vec![TaskClaimEvent {
            event: Some(pin.clone().into()),
        }];
        Ok(Decision::events(Events::from_first(opening, events)))
    }
}
