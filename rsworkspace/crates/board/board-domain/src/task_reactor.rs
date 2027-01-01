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
fn can_plan(settled: u64, plan: &ReactionPlanned) -> bool {
    plan.timer == Some(true)
        || (plan.source_sequence > settled && (plan.has_more_targets != Some(true) || !plan.targets.is_empty()))
}

impl TryFrom<TaskReactorStateSnapshot> for TaskReactor {
    type Error = StaleReactionError;

    fn try_from(value: TaskReactorStateSnapshot) -> Result<Self, Self::Error> {
        if value
            .pending
            .as_option()
            .is_some_and(|plan| !can_plan(value.settled, plan))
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
    fn evolve(mut self, event: &TaskReactorEvent) -> Result<Self, StaleReactionError> {
        match event.event.as_ref() {
            Some(Event::Imported(cursor))
                if self.0.initialized != Some(true) && self.0.settled == 0 && !self.0.pending.is_set() =>
            {
                self.0.settled = cursor.source_sequence;
                self.0.resume_after = Default::default();
            }
            Some(Event::Checkpoint(cursor)) if !self.0.pending.is_set() && cursor.source_sequence > self.0.settled => {
                self.0.settled = cursor.source_sequence;
                self.0.resume_after = Default::default();
            }
            Some(Event::Planned(plan)) if !self.0.pending.is_set() && can_plan(self.0.settled, plan) => {
                self.0.pending = plan.as_ref().clone().into();
            }
            Some(Event::Settled(done))
                if self
                    .0
                    .pending
                    .as_option()
                    .is_some_and(|p| p.source_sequence == done.source_sequence) =>
            {
                if let Some(plan) = self.0.pending.as_option()
                    && plan.timer != Some(true)
                {
                    if plan.has_more_targets == Some(true) {
                        let last = plan.targets.last().ok_or(StaleReactionError)?;
                        self.0.resume_after = last.clone().into();
                        self.0.settled = done.source_sequence.checked_sub(1).ok_or(StaleReactionError)?;
                    } else {
                        self.0.resume_after = Default::default();
                        self.0.settled = done.source_sequence;
                    }
                }
                self.0.pending = Default::default();
            }
            _ => return Err(StaleReactionError),
        }
        self.0.initialized = Some(true);
        Ok(self)
    }
}

impl Terminal for TaskReactor {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

pub struct React(pub Event);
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
        let state = state.into_state();
        let event = TaskReactorEvent {
            event: Some(command.0.clone()),
        };
        state.clone().evolve(&event)?;
        Ok(Decision::event(event))
    }
}

#[cfg(test)]
mod tests;
