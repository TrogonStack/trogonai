use std::collections::{BTreeMap, BTreeSet};
use trogon_decider::{Active, Decider, Decision, Evolve, StateSnapshot, Terminal, TerminalCheck, WritePrecondition};
use trogonai_board_coordination_proto::tasks::{
    state_v1::TaskGraphStateSnapshot,
    v1::{__buffa::oneof::task_graph_event::Event, TaskGraphEvent, TaskNeedsProposed, TaskRegistered},
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskGraph {
    snapshot: TaskGraphStateSnapshot,
    rows: BTreeMap<String, usize>,
    pending_ids: BTreeMap<String, usize>,
    pending_tasks: BTreeMap<String, String>,
}

impl StateSnapshot for TaskGraph {
    type Payload = TaskGraphStateSnapshot;
}
impl TryFrom<TaskGraphStateSnapshot> for TaskGraph {
    type Error = GraphError;

    fn try_from(mut value: TaskGraphStateSnapshot) -> Result<Self, Self::Error> {
        value.committed.clear();
        value.abandoned.clear();
        let mut rows = BTreeMap::new();
        for (i, row) in value.tasks.iter().enumerate() {
            if rows.insert(row.task.clone(), i).is_some() {
                return Err(GraphError::Invalid);
            }
        }
        let mut pending_ids = BTreeMap::new();
        let mut pending_tasks = BTreeMap::new();
        for (i, proposal) in value.pending.iter().enumerate() {
            if !rows.contains_key(&proposal.task)
                || pending_ids.insert(proposal.proposal.clone(), i).is_some()
                || pending_tasks
                    .insert(proposal.task.clone(), proposal.proposal.clone())
                    .is_some()
            {
                return Err(GraphError::Invalid);
            }
        }
        Ok(Self {
            snapshot: value,
            rows,
            pending_ids,
            pending_tasks,
        })
    }
}
impl AsRef<TaskGraphStateSnapshot> for TaskGraph {
    fn as_ref(&self) -> &TaskGraphStateSnapshot {
        &self.snapshot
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
        self.rows.get(id).map(|i| &self.snapshot.tasks[*i])
    }

    fn take_pending(&mut self, id: &str) -> Result<TaskNeedsProposed, GraphError> {
        let index = self.pending_ids.remove(id).ok_or(GraphError::AlreadyApplied)?;
        let pending = self.snapshot.pending.swap_remove(index);
        self.pending_tasks.remove(&pending.task);
        if let Some(moved) = self.snapshot.pending.get(index) {
            self.pending_ids.insert(moved.proposal.clone(), index);
        }
        Ok(pending)
    }

    fn check(&self, event: &Event) -> Result<(), GraphError> {
        match event {
            Event::Registered(row) => {
                if self.pending_tasks.contains_key(&row.task) {
                    return Err(GraphError::Pending);
                }
                if self
                    .row(&row.task)
                    .is_some_and(|old| old.thread_position >= row.thread_position)
                {
                    return Err(GraphError::AlreadyApplied);
                }
            }
            Event::Proposed(proposal) => {
                if self.pending_ids.contains_key(&proposal.proposal) {
                    return Err(GraphError::AlreadyApplied);
                }
                self.validate(proposal)?;
            }
            Event::Committed(commit) if !self.pending_ids.contains_key(&commit.proposal) => {
                return Err(GraphError::AlreadyApplied);
            }
            Event::Abandoned(abandon) if !self.pending_ids.contains_key(&abandon.proposal) => {
                return Err(GraphError::AlreadyApplied);
            }
            _ => {}
        }
        Ok(())
    }

    fn validate(&self, proposed: &TaskNeedsProposed) -> Result<(), GraphError> {
        if self.pending_tasks.contains_key(&proposed.task) {
            return Err(GraphError::Pending);
        }
        let mut todo: Vec<_> = proposed.needs.iter().collect();
        let mut seen = BTreeSet::new();
        let mut missing = BTreeSet::new();
        if self.row(&proposed.task).is_none() {
            missing.insert(proposed.task.clone());
        }
        while let Some(id) = todo.pop() {
            if id == &proposed.task {
                return Err(GraphError::Cycle);
            }
            if !seen.insert(id) {
                continue;
            }
            if let Some(row) = self.row(id) {
                todo.extend(row.needs.iter());
            } else {
                missing.insert(id.clone());
            }
            if let Some(index) = self.pending_tasks.get(id).and_then(|p| self.pending_ids.get(p)) {
                let pending = &self.snapshot.pending[*index];
                todo.extend(pending.needs.iter());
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
    fn evolve(self, event: &TaskGraphEvent) -> Result<Self, GraphError> {
        let mut state = self;
        let event = event.event.as_ref().ok_or(GraphError::Invalid)?;
        state.check(event)?;
        match event {
            Event::Registered(row) => {
                if let Some(i) = state.rows.get(&row.task) {
                    state.snapshot.tasks[*i].clone_from(row);
                } else {
                    state.rows.insert(row.task.clone(), state.snapshot.tasks.len());
                    state.snapshot.tasks.push(row.as_ref().clone());
                }
            }
            Event::Proposed(p) => {
                state.pending_tasks.insert(p.task.clone(), p.proposal.clone());
                state
                    .pending_ids
                    .insert(p.proposal.clone(), state.snapshot.pending.len());
                state.snapshot.pending.push(p.as_ref().clone());
            }
            Event::Committed(c) => {
                let pending = state.take_pending(&c.proposal)?;
                let row = &mut state.snapshot.tasks[*state.rows.get(&pending.task).ok_or(GraphError::Invalid)?];
                if c.thread_position > row.thread_position && c.thread_position > pending.expected_position {
                    row.needs = pending.needs;
                    row.thread_position = c.thread_position;
                }
            }
            Event::Abandoned(a) => {
                state.take_pending(&a.proposal)?;
            }
        }
        Ok(state)
    }
}

impl Terminal for TaskGraph {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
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
    fn decide(state: Active<TaskGraph>, command: &Self) -> Result<Decision<Self>, GraphError> {
        let state = state.into_state();
        if let Event::Proposed(proposal) = &command.0
            && state
                .row(&proposal.task)
                .is_some_and(|row| row.thread_position > proposal.expected_position)
        {
            return Err(GraphError::AlreadyApplied);
        }
        state.check(&command.0)?;
        Ok(Decision::event(TaskGraphEvent {
            event: Some(command.0.clone()),
        }))
    }
}

#[cfg(test)]
mod tests;
