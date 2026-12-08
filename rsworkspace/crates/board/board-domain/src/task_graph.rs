use std::collections::BTreeSet;
use trogon_decider::{Decider, Decision, Evolve, StateSnapshot, WritePrecondition};
use trogonai_proto::board::tasks::{
    state_v1::TaskGraphStateSnapshot,
    v1::{__buffa::oneof::task_graph_event::Event, TaskGraphEvent, TaskNeedsProposed, TaskRegistered},
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskGraph(pub TaskGraphStateSnapshot);

impl StateSnapshot for TaskGraph {
    type Payload = TaskGraphStateSnapshot;
}
impl From<TaskGraphStateSnapshot> for TaskGraph {
    fn from(value: TaskGraphStateSnapshot) -> Self {
        Self(value)
    }
}
impl AsRef<TaskGraphStateSnapshot> for TaskGraph {
    fn as_ref(&self) -> &TaskGraphStateSnapshot {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum GraphError {
    #[error("dependency cycle")]
    Cycle,
    #[error("unindexed tasks: {0:?}")]
    NotIndexed(Vec<String>),
    #[error("task already has a pending proposal")]
    Pending,
    #[error("graph transition already applied")]
    AlreadyApplied,
    #[error("invalid graph transition")]
    Invalid,
}

impl TaskGraph {
    fn row(&self, id: &str) -> Option<&TaskRegistered> {
        self.0.tasks.iter().find(|row| row.task == id)
    }

    fn validate(&self, proposed: &TaskNeedsProposed) -> Result<(), GraphError> {
        if self.0.pending.iter().any(|p| p.task == proposed.task) {
            return Err(GraphError::Pending);
        }
        let mut todo = proposed.needs.clone();
        let mut seen = BTreeSet::new();
        let mut missing = BTreeSet::new();
        if self.row(&proposed.task).is_none() {
            missing.insert(proposed.task.clone());
        }
        while let Some(id) = todo.pop() {
            if id == proposed.task {
                return Err(GraphError::Cycle);
            }
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(row) = self.row(&id) {
                todo.extend(row.needs.iter().cloned());
            } else {
                missing.insert(id.clone());
            }
            if let Some(pending) = self.0.pending.iter().find(|p| p.task == id) {
                todo.extend(pending.needs.iter().cloned());
            }
        }
        if missing.is_empty() {
            Ok(())
        } else {
            Err(GraphError::NotIndexed(missing.into_iter().collect()))
        }
    }
}

impl Evolve<TaskGraphEvent> for TaskGraph {
    type Error = GraphError;
    fn evolve(mut self, event: &TaskGraphEvent) -> Result<Self, GraphError> {
        match event.event.as_ref().ok_or(GraphError::Invalid)? {
            Event::Registered(row) => {
                if self.0.pending.iter().any(|p| p.task == row.task) {
                    return Err(GraphError::Pending);
                }
                if let Some(old) = self.0.tasks.iter_mut().find(|r| r.task == row.task) {
                    if old.thread_position >= row.thread_position {
                        return Err(GraphError::AlreadyApplied);
                    }
                    *old = row.as_ref().clone();
                } else {
                    self.0.tasks.push(row.as_ref().clone());
                }
            }
            Event::Proposed(p) => {
                if self.0.committed.contains(&p.proposal)
                    || self.0.abandoned.contains(&p.proposal)
                    || self.0.pending.iter().any(|old| old.proposal == p.proposal)
                {
                    return Err(GraphError::AlreadyApplied);
                }
                self.validate(p)?;
                self.0.pending.push(p.as_ref().clone());
            }
            Event::Committed(c) => {
                if self.0.committed.contains(&c.proposal) {
                    return Err(GraphError::AlreadyApplied);
                }
                let index = self
                    .0
                    .pending
                    .iter()
                    .position(|p| p.proposal == c.proposal)
                    .ok_or(GraphError::Invalid)?;
                let pending = self.0.pending.remove(index);
                let row = self
                    .0
                    .tasks
                    .iter_mut()
                    .find(|r| r.task == pending.task)
                    .ok_or(GraphError::Invalid)?;
                row.needs = pending.needs;
                row.thread_position = c.thread_position;
                self.0.committed.push(c.proposal.clone());
            }
            Event::Abandoned(a) => {
                if self.0.abandoned.contains(&a.proposal) {
                    return Err(GraphError::AlreadyApplied);
                }
                let index = self
                    .0
                    .pending
                    .iter()
                    .position(|p| p.proposal == a.proposal)
                    .ok_or(GraphError::Invalid)?;
                self.0.pending.remove(index);
                self.0.abandoned.push(a.proposal.clone());
            }
        }
        Ok(self)
    }
}

pub struct TaskGraphCommand(pub Event);
impl Decider for TaskGraphCommand {
    type StreamId = str;
    type State = TaskGraph;
    type Event = TaskGraphEvent;
    type DecideError = GraphError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        "graph"
    }
    fn decide(state: &TaskGraph, command: &Self) -> Result<Decision<Self>, GraphError> {
        let event = TaskGraphEvent {
            event: Some(command.0.clone()),
        };
        state.clone().evolve(&event)?;
        Ok(Decision::event(event))
    }
}

#[cfg(test)]
mod tests;
