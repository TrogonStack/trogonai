use trogon_decider::{Decider, Decision, Events, Evolve, WritePrecondition};
use trogonai_proto::board::tasks::v1::{
    __buffa::oneof::task_claim_event::Event, ClaimOpened, ClaimPinned, ClaimWon, TaskClaimEvent,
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
    Won {
        request: ClaimOpened,
        pin: ClaimPinned,
    },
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
                Ok(Self::Won { request, pin })
            }
            _ => Err(ClaimError::InvalidTransition),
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

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, ClaimError> {
        match (state, &command.transition) {
            (
                TaskClaimState::Idle { request, .. }
                | TaskClaimState::Pinned { request, .. }
                | TaskClaimState::Won { request, .. },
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
            (TaskClaimState::Won { pin, .. }, Event::Won(candidate))
                if pin.attempt == candidate.attempt && pin.thread == candidate.thread =>
            {
                return Err(ClaimError::AlreadyApplied);
            }
            _ => {}
        }
        let event = TaskClaimEvent {
            event: Some(command.transition.clone()),
        };
        state.clone().evolve(&event)?;
        Ok(Decision::event(event))
    }
}

#[cfg(test)]
mod tests;

pub struct OpenTaskClaim {
    pub subject_id: String,
    pub request: ClaimOpened,
    pub candidate: Option<ClaimPinned>,
    pub won: bool,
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

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, ClaimError> {
        let opening = TaskClaimCommand {
            subject_id: command.subject_id.clone(),
            transition: command.request.clone().into(),
        };
        TaskClaimCommand::decide(state, &opening)?;
        let Some(pin) = &command.candidate else {
            return if command.won {
                Err(ClaimError::InvalidTransition)
            } else {
                Ok(Decision::event(TaskClaimEvent {
                    event: Some(opening.transition),
                }))
            };
        };
        if pin.attempt != 1 {
            return Err(ClaimError::InvalidTransition);
        }
        let mut events = vec![TaskClaimEvent {
            event: Some(pin.clone().into()),
        }];
        if command.won {
            events.push(TaskClaimEvent {
                event: Some(
                    ClaimWon {
                        attempt: 1,
                        thread: pin.thread.clone(),
                    }
                    .into(),
                ),
            });
        }
        Ok(Decision::events(Events::from_first(
            TaskClaimEvent {
                event: Some(opening.transition),
            },
            events,
        )))
    }
}
