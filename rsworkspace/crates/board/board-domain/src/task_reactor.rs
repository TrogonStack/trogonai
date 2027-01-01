use trogon_decider::{Active, Decider, Decision, Evolve, StateSnapshot, Terminal, TerminalCheck, WritePrecondition};
use trogonai_board_coordination_proto::tasks::{
    state_v1::TaskReactorStateSnapshot,
    v1::{__buffa::oneof::task_reactor_event::Event, ReactionPlanned, TaskReactorEvent},
};

#[derive(Default, Clone, Debug)]
pub struct TaskReactor(TaskReactorStateSnapshot);
impl StateSnapshot for TaskReactor {
    type Payload = TaskReactorStateSnapshot;
}
fn valid_continuation(plan: &ReactionPlanned) -> bool {
    plan.timer == Some(true) || plan.has_more_targets != Some(true) || !plan.targets.is_empty()
}

fn advances(settled: u64, plan: &ReactionPlanned) -> bool {
    plan.timer == Some(true) || plan.source_sequence > settled
}

impl TaskReactor {
    fn accepts(&self, event: &Event) -> Result<(), StaleReactionError> {
        let state = &self.0;
        match (state.pending.as_option(), event) {
            (None, Event::Imported(_)) if state.initialized != Some(true) && state.settled == 0 => Ok(()),
            (None, Event::Checkpoint(cursor)) if cursor.source_sequence > state.settled => Ok(()),
            (None, Event::Planned(plan)) if advances(state.settled, plan) => Ok(()),
            (Some(plan), Event::Settled(done)) if plan.source_sequence == done.source_sequence => Ok(()),
            _ => Err(StaleReactionError),
        }
    }
}

impl TryFrom<TaskReactorStateSnapshot> for TaskReactor {
    type Error = StaleReactionError;

    fn try_from(value: TaskReactorStateSnapshot) -> Result<Self, Self::Error> {
        if value
            .pending
            .as_option()
            .is_some_and(|plan| !valid_continuation(plan) || !advances(value.settled, plan))
        {
            return Err(StaleReactionError);
        }
        Ok(Self(value))
    }
}
impl AsRef<TaskReactorStateSnapshot> for TaskReactor {
    fn as_ref(&self) -> &TaskReactorStateSnapshot {
        &self.0
    }
}

#[derive(Debug, thiserror::Error)]
#[error("reaction already settled or another plan is pending")]
pub struct StaleReactionError;

impl Evolve<TaskReactorEvent> for TaskReactor {
    type Error = StaleReactionError;
    fn evolve(self, event: &TaskReactorEvent) -> Result<Self, StaleReactionError> {
        let mut state = self;
        let event = event.event.as_ref().ok_or(StaleReactionError)?;
        state.accepts(event)?;
        match event {
            Event::Imported(cursor) => {
                state.0.settled = cursor.source_sequence;
                state.0.resume_after = Default::default();
            }
            Event::Checkpoint(cursor) => {
                state.0.settled = cursor.source_sequence;
                state.0.resume_after = Default::default();
            }
            Event::Planned(plan) => {
                if !valid_continuation(plan) {
                    return Err(StaleReactionError);
                }
                state.0.pending = plan.as_ref().clone().into();
            }
            Event::Settled(done) => {
                let mut plan = std::mem::take(&mut state.0.pending)
                    .into_option()
                    .ok_or(StaleReactionError)?;
                if plan.timer != Some(true) {
                    if plan.has_more_targets == Some(true) {
                        state.0.resume_after = plan.targets.pop().ok_or(StaleReactionError)?.into();
                        state.0.settled = done.source_sequence.checked_sub(1).ok_or(StaleReactionError)?;
                    } else {
                        state.0.resume_after = Default::default();
                        state.0.settled = done.source_sequence;
                    }
                }
            }
        }
        state.0.initialized = Some(true);
        Ok(state)
    }
}

impl Terminal for TaskReactor {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

pub struct React(Event);

impl React {
    pub fn new(event: Event) -> Result<Self, StaleReactionError> {
        if let Event::Planned(plan) = &event
            && !valid_continuation(plan)
        {
            return Err(StaleReactionError);
        }
        Ok(Self(event))
    }
}

impl Decider for React {
    type StreamId = str;
    type State = TaskReactor;
    type Event = TaskReactorEvent;
    type DecideError = StaleReactionError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        "reactor"
    }
    fn decide(state: Active<TaskReactor>, command: &Self) -> Result<Decision<Self>, StaleReactionError> {
        state.accepts(&command.0)?;
        Ok(Decision::event(TaskReactorEvent {
            event: Some(command.0.clone()),
        }))
    }
}

#[cfg(test)]
mod tests;
