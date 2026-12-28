use std::collections::HashMap;
use trogon_decider_runtime::Evolve;

use super::RouteError;
use super::event::RouteEvent;
use super::types::{RouteCommand, RouteState};

/// Replay of one Team's direct-message route history. Default is untouched peer mesh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RouteAggregate {
    pub revision: u64,
    pub supervisor: Option<String>,
    pub project: Option<String>,
    pub team: Option<String>,
    pub decisions: HashMap<String, RouteCommand>,
}

impl Default for RouteAggregate {
    fn default() -> Self {
        Self {
            revision: 1,
            supervisor: None,
            project: None,
            team: None,
            decisions: HashMap::new(),
        }
    }
}

impl RouteAggregate {
    pub(crate) fn view(&self) -> RouteState {
        RouteState {
            revision: self.revision,
            supervisor: self.supervisor.clone(),
        }
    }
}

impl Evolve<RouteEvent> for RouteAggregate {
    type Error = RouteError;

    fn evolve(mut self, event: &RouteEvent) -> Result<Self, Self::Error> {
        let next = self.revision.checked_add(1).ok_or(RouteError::InvalidHistory)?;
        if event.revision != next || event.at_unix_ms == 0 {
            return Err(RouteError::InvalidHistory);
        }
        if event.project.is_empty() || event.team.is_empty() {
            return Err(RouteError::InvalidHistory);
        }
        match (&self.project, &self.team) {
            (None, None) => {
                self.project = Some(event.project.clone());
                self.team = Some(event.team.clone());
            }
            (Some(project), Some(team)) if project == &event.project && team == &event.team => {}
            _ => return Err(RouteError::InvalidHistory),
        }
        let command = RouteCommand {
            project: event.project.clone(),
            team: event.team.clone(),
            expected_revision: self.revision,
            request_id: event.request_id.clone(),
            actor: event.actor.clone(),
            supervisor: event.supervisor.clone(),
        };
        command.validate().map_err(|_| RouteError::InvalidHistory)?;
        if self.decisions.insert(event.request_id.clone(), command).is_some() {
            return Err(RouteError::InvalidHistory);
        }
        self.revision = event.revision;
        self.supervisor = event.supervisor.clone();
        Ok(self)
    }
}
