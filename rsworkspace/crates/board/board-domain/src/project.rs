//! Board projects: a tenant-scoped outcome, timeline, membership set, and health history.

use crate::issue::IssueStatus;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use trogon_decider::{
    Decider, Decision, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, Evolve, WritePrecondition,
};
use trogon_decider_runtime::EventIdentity;

mod constants;
pub use constants::{
    MAX_PROJECT_HEALTH_UPDATES, MAX_PROJECT_MILESTONES, PROJECT_CALCULATION_SCOPE_VISIBLE_MEMBERS, PROJECTS_EVENT_TYPE,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectLifecycle {
    #[default]
    Active,
    Completed,
    Archived,
}

impl ProjectLifecycle {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Completed => "completed",
            Self::Archived => "archived",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "completed" => Some(Self::Completed),
            "archived" => Some(Self::Archived),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectHealth {
    OnTrack,
    AtRisk,
    OffTrack,
}

impl ProjectHealth {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OnTrack => "on_track",
            Self::AtRisk => "at_risk",
            Self::OffTrack => "off_track",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "on_track" => Some(Self::OnTrack),
            "at_risk" => Some(Self::AtRisk),
            "off_track" => Some(Self::OffTrack),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMilestone {
    pub id: String,
    pub name: String,
    pub date: String,
    pub position: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMembership {
    pub board_id: String,
    pub issue_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned_start_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned_target_date: Option<String>,
    pub linked_at_ms: u64,
}

impl ProjectMembership {
    pub fn key(board_id: &str, issue_id: &str) -> String {
        format!("{board_id}:{issue_id}")
    }

    pub fn coordinate(&self) -> String {
        Self::key(&self.board_id, &self.issue_id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectHealthUpdate {
    pub id: String,
    pub author: String,
    pub health: ProjectHealth,
    pub explanation: String,
    pub occurred_on: String,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub tenant_id: String,
    pub home_board_id: String,
    pub id: String,
    pub revision: u64,
    pub name: String,
    pub outcome: String,
    pub lead_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_date: Option<String>,
    pub lifecycle: ProjectLifecycle,
    #[serde(default)]
    pub milestones: Vec<ProjectMilestone>,
    #[serde(default)]
    pub memberships: BTreeMap<String, ProjectMembership>,
    #[serde(default)]
    pub health_updates: Vec<ProjectHealthUpdate>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

impl Project {
    pub fn latest_health_update(&self) -> Option<&ProjectHealthUpdate> {
        self.health_updates.iter().max_by(|a, b| {
            (a.occurred_on.as_str(), a.created_at_ms, a.id.as_str()).cmp(&(
                b.occurred_on.as_str(),
                b.created_at_ms,
                b.id.as_str(),
            ))
        })
    }

    pub fn progress<'a>(&self, statuses: impl IntoIterator<Item = &'a IssueStatus>) -> ProjectProgress {
        let mut progress = ProjectProgress {
            calculation_scope: PROJECT_CALCULATION_SCOPE_VISIBLE_MEMBERS.into(),
            ..Default::default()
        };
        for status in statuses {
            progress.visible_members = progress.visible_members.saturating_add(1);
            match status {
                IssueStatus::Done => {
                    progress.eligible_members = progress.eligible_members.saturating_add(1);
                    progress.completed_members = progress.completed_members.saturating_add(1);
                }
                IssueStatus::NotPlanned | IssueStatus::Duplicate { .. } => {}
                _ => progress.eligible_members = progress.eligible_members.saturating_add(1),
            }
        }
        progress.percent_completed = (u64::from(progress.completed_members) * 100)
            .checked_div(u64::from(progress.eligible_members))
            .and_then(|percent| u32::try_from(percent).ok());
        progress
    }

    fn validate(&self) -> Result<(), ProjectError> {
        if !valid_project_id(&self.id)
            || !valid_board_id(&self.home_board_id)
            || self.tenant_id.trim().is_empty()
            || self.tenant_id.len() > 128
            || !valid_name(&self.name)
            || self.outcome.trim().is_empty()
            || self.outcome.len() > 4096
            || self.lead_id.trim().is_empty()
            || self.lead_id.len() > 256
            || !valid_optional_date(self.start_date.as_deref())
            || !valid_optional_date(self.target_date.as_deref())
            || self
                .start_date
                .as_deref()
                .zip(self.target_date.as_deref())
                .is_some_and(|(start, target)| target < start)
            || self.revision == 0
            || self.created_at_ms == 0
            || self.updated_at_ms < self.created_at_ms
        {
            return Err(ProjectError::Invalid("project"));
        }
        if self.milestones.len() > MAX_PROJECT_MILESTONES {
            return Err(ProjectError::Invalid("project milestone limit"));
        }
        let mut milestone_ids = BTreeSet::new();
        for milestone in &self.milestones {
            if !valid_id(&milestone.id)
                || !milestone_ids.insert(milestone.id.as_str())
                || !valid_name(&milestone.name)
                || !valid_date(&milestone.date)
                || self
                    .start_date
                    .as_deref()
                    .is_some_and(|start| milestone.date.as_str() < start)
                || self
                    .target_date
                    .as_deref()
                    .is_some_and(|target| milestone.date.as_str() > target)
            {
                return Err(ProjectError::Invalid("project milestone"));
            }
        }
        let mut membership_ids = BTreeSet::new();
        for membership in self.memberships.values() {
            if !valid_board_id(&membership.board_id)
                || !valid_id(&membership.issue_id)
                || !membership_ids.insert(membership.coordinate())
                || !valid_optional_date(membership.planned_start_date.as_deref())
                || !valid_optional_date(membership.planned_target_date.as_deref())
                || membership
                    .planned_start_date
                    .as_deref()
                    .zip(membership.planned_target_date.as_deref())
                    .is_some_and(|(start, target)| target < start)
            {
                return Err(ProjectError::Invalid("project membership"));
            }
        }
        if self.health_updates.len() > MAX_PROJECT_HEALTH_UPDATES {
            return Err(ProjectError::Invalid("project health update limit"));
        }
        let mut update_ids = BTreeSet::new();
        for update in &self.health_updates {
            if !valid_id(&update.id)
                || !update_ids.insert(update.id.as_str())
                || update.author.trim().is_empty()
                || update.author.len() > 256
                || update.explanation.trim().is_empty()
                || update.explanation.len() > 4096
                || !valid_date(&update.occurred_on)
                || update.created_at_ms == 0
            {
                return Err(ProjectError::Invalid("project health update"));
            }
        }
        Ok(())
    }

    fn advance(&mut self, now: u64) -> Result<(), ProjectError> {
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or(ProjectError::Invalid("project revision"))?;
        self.updated_at_ms = now.max(self.updated_at_ms);
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectProgress {
    pub calculation_scope: String,
    pub visible_members: u32,
    pub eligible_members: u32,
    pub completed_members: u32,
    pub percent_completed: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateProject {
    pub home_board_id: String,
    pub name: String,
    pub outcome: String,
    pub lead_id: String,
    pub start_date: Option<String>,
    pub target_date: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectIntent {
    Create(CreateProject),
    UpdateDetails {
        name: Option<String>,
        outcome: Option<String>,
        lead_id: Option<String>,
        start_date: Option<Option<String>>,
        target_date: Option<Option<String>>,
    },
    LinkMemberships {
        memberships: Vec<ProjectMembership>,
    },
    UnlinkMembership {
        board_id: String,
        issue_id: String,
    },
    PostHealthUpdate {
        update: ProjectHealthUpdate,
    },
    SetLifecycle {
        lifecycle: ProjectLifecycle,
    },
    SaveMilestone {
        milestone: ProjectMilestone,
    },
    RemoveMilestone {
        milestone_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectCommand {
    pub tenant_id: String,
    pub project_id: String,
    pub expected_revision: u64,
    pub actor: String,
    pub can_edit: bool,
    pub now: u64,
    pub intent: ProjectIntent,
}

impl ProjectCommand {
    fn changed(project: Project, operation: &str) -> ProjectEvent {
        ProjectEvent {
            operation: operation.into(),
            project,
        }
    }
}

impl Decider for ProjectCommand {
    type StreamId = str;
    type State = ProjectState;
    type Event = ProjectEvent;
    type DecideError = ProjectError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.tenant_id
    }

    fn decide(state: &ProjectState, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if !command.can_edit {
            return Err(ProjectError::Denied);
        }
        let (project, operation) = match &command.intent {
            ProjectIntent::Create(create) => {
                if command.expected_revision != 0 {
                    return Err(ProjectError::RevisionConflict);
                }
                if state.projects.contains_key(&command.project_id) {
                    return Err(ProjectError::AlreadyExists);
                }
                let project = Project {
                    tenant_id: command.tenant_id.clone(),
                    home_board_id: create.home_board_id.clone(),
                    id: command.project_id.clone(),
                    revision: 1,
                    name: create.name.clone(),
                    outcome: create.outcome.clone(),
                    lead_id: create.lead_id.clone(),
                    start_date: create.start_date.clone(),
                    target_date: create.target_date.clone(),
                    lifecycle: ProjectLifecycle::Active,
                    milestones: Vec::new(),
                    memberships: BTreeMap::new(),
                    health_updates: Vec::new(),
                    created_at_ms: command.now,
                    updated_at_ms: command.now,
                };
                project.validate()?;
                (project, "created")
            }
            intent => {
                let current = state.projects.get(&command.project_id).ok_or(ProjectError::Missing)?;
                if current.tenant_id != command.tenant_id {
                    return Err(ProjectError::TenantMismatch);
                }
                if let ProjectIntent::PostHealthUpdate { update } = intent
                    && let Some(previous) = current.health_updates.iter().find(|item| item.id == update.id)
                {
                    // The server assigns the timestamp anew on every attempt.
                    if previous.author != update.author
                        || previous.health != update.health
                        || previous.explanation != update.explanation
                        || previous.occurred_on != update.occurred_on
                    {
                        return Err(ProjectError::Invalid("project health update id"));
                    }
                    return Err(ProjectError::Unchanged);
                }
                if current.revision != command.expected_revision {
                    return Err(ProjectError::RevisionConflict);
                }
                let mut project = current.clone();
                let operation = match intent {
                    ProjectIntent::Create(_) => return Err(ProjectError::Invalid("project intent")),
                    ProjectIntent::UpdateDetails {
                        name,
                        outcome,
                        lead_id,
                        start_date,
                        target_date,
                    } => {
                        let mut changed = false;
                        if let Some(name) = name
                            && project.name != *name
                        {
                            project.name.clone_from(name);
                            changed = true;
                        }
                        if let Some(outcome) = outcome
                            && project.outcome != *outcome
                        {
                            project.outcome.clone_from(outcome);
                            changed = true;
                        }
                        if let Some(lead_id) = lead_id
                            && project.lead_id != *lead_id
                        {
                            project.lead_id.clone_from(lead_id);
                            changed = true;
                        }
                        if let Some(start_date) = start_date
                            && project.start_date != *start_date
                        {
                            project.start_date.clone_from(start_date);
                            changed = true;
                        }
                        if let Some(target_date) = target_date
                            && project.target_date != *target_date
                        {
                            project.target_date.clone_from(target_date);
                            changed = true;
                        }
                        if !changed {
                            return Err(ProjectError::Unchanged);
                        }
                        "details_updated"
                    }
                    ProjectIntent::LinkMemberships { memberships } => {
                        let mut changed = false;
                        for membership in memberships {
                            let key = membership.coordinate();
                            match project.memberships.get_mut(&key) {
                                Some(existing)
                                    if existing.planned_start_date == membership.planned_start_date
                                        && existing.planned_target_date == membership.planned_target_date => {}
                                Some(existing) => {
                                    existing.planned_start_date = membership.planned_start_date.clone();
                                    existing.planned_target_date = membership.planned_target_date.clone();
                                    changed = true;
                                }
                                None => {
                                    project.memberships.insert(key, membership.clone());
                                    changed = true;
                                }
                            }
                        }
                        if !changed {
                            return Err(ProjectError::Unchanged);
                        }
                        "memberships_linked"
                    }
                    ProjectIntent::UnlinkMembership { board_id, issue_id } => {
                        if project
                            .memberships
                            .remove(&ProjectMembership::key(board_id, issue_id))
                            .is_none()
                        {
                            return Err(ProjectError::Unchanged);
                        }
                        "membership_unlinked"
                    }
                    ProjectIntent::PostHealthUpdate { update } => {
                        project.health_updates.push(update.clone());
                        "health_updated"
                    }
                    ProjectIntent::SetLifecycle { lifecycle } => {
                        if project.lifecycle == *lifecycle {
                            return Err(ProjectError::Unchanged);
                        }
                        project.lifecycle = *lifecycle;
                        "lifecycle_changed"
                    }
                    ProjectIntent::SaveMilestone { milestone } => {
                        if let Some(existing) = project.milestones.iter().find(|item| item.id == milestone.id) {
                            if existing == milestone {
                                return Err(ProjectError::Unchanged);
                            }
                            project.milestones.retain(|item| item.id != milestone.id);
                            project.milestones.push(milestone.clone());
                        } else {
                            project.milestones.push(milestone.clone());
                        }
                        project
                            .milestones
                            .sort_by_key(|item| (item.date.clone(), item.position, item.id.clone()));
                        "milestone_saved"
                    }
                    ProjectIntent::RemoveMilestone { milestone_id } => {
                        if !project.milestones.iter().any(|item| &item.id == milestone_id) {
                            return Err(ProjectError::Unchanged);
                        }
                        project.milestones.retain(|item| &item.id != milestone_id);
                        "milestone_removed"
                    }
                };
                project.advance(command.now)?;
                project.validate()?;
                (project, operation)
            }
        };
        Ok(Decision::event(Self::changed(project, operation)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectEvent {
    pub operation: String,
    pub project: Project,
}

impl EventType for ProjectEvent {
    type Error = std::convert::Infallible;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(PROJECTS_EVENT_TYPE)
    }
}

impl EventIdentity for ProjectEvent {}

impl EventEncode for ProjectEvent {
    type Error = serde_json::Error;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}

impl EventDecode for ProjectEvent {
    type Error = serde_json::Error;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if event.event_type != PROJECTS_EVENT_TYPE {
            return Ok(EventDecodeOutcome::Skipped);
        }
        serde_json::from_slice(event.payload).map(EventDecodeOutcome::Decoded)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectState {
    pub projects: BTreeMap<String, Project>,
}

impl ProjectState {
    pub fn project(&self, id: &str) -> Option<&Project> {
        self.projects.get(id)
    }
}

impl Evolve<ProjectEvent> for ProjectState {
    type Error = ProjectError;

    fn evolve(mut self, event: &ProjectEvent) -> Result<Self, Self::Error> {
        let project = &event.project;
        if event.operation.trim().is_empty() || event.operation.len() > 64 {
            return Err(ProjectError::Invalid("project event"));
        }
        project.validate()?;
        match self.projects.get(&project.id) {
            Some(current)
                if current.tenant_id == project.tenant_id && project.revision == current.revision.saturating_add(1) => {
            }
            None if project.revision == 1 => {}
            _ => return Err(ProjectError::Invalid("project event revision")),
        }
        self.projects.insert(project.id.clone(), project.clone());
        Ok(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProjectError {
    #[error("project not found")]
    Missing,
    #[error("project already exists")]
    AlreadyExists,
    #[error("project revision changed")]
    RevisionConflict,
    #[error("project access denied")]
    Denied,
    #[error("project tenant mismatch")]
    TenantMismatch,
    #[error("project unchanged")]
    Unchanged,
    #[error("invalid {0}")]
    Invalid(&'static str),
}

fn valid_project_suffix(id: &str) -> bool {
    id.len() == 26 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

pub fn valid_new_project_id(value: &str) -> bool {
    value.strip_prefix("bpr_").is_some_and(valid_project_suffix)
}

pub fn valid_project_id(value: &str) -> bool {
    valid_new_project_id(value) || value.strip_prefix("bpr-").is_some_and(valid_project_suffix)
}

fn valid_board_id(value: &str) -> bool {
    // Project replay must still accept the original alphanumeric references.
    crate::board::valid_new_board_id(value)
        || value
            .strip_prefix("brd-")
            .is_some_and(|id| id.len() == 26 && id.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':'))
}

fn valid_name(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 160
}

fn valid_optional_date(value: Option<&str>) -> bool {
    value.is_none_or(valid_date)
}

fn valid_date(value: &str) -> bool {
    value.len() == 10 && chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok()
}

#[cfg(test)]
mod tests;
