//! Board projects: a tenant-scoped outcome, timeline, membership set, and health history.

use crate::board::{valid_board_id, valid_issue_id, valid_prefixed_ulid};
use crate::issue::IssueStatus;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use trogon_decider::{
    Active, Decider, Decision, EventData, EventDecode, EventEncode, EventType, Evolve, Terminal, TerminalCheck,
    WritePrecondition,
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
    pub parent: String,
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
        check_identity(&self.parent, &self.id)?;
        check_details(
            Some(&self.name),
            Some(&self.outcome),
            Some(&self.lead_id),
            self.start_date.as_deref(),
            self.target_date.as_deref(),
        )?;
        if !valid_board_id(&self.home_board_id)
            || self.revision == 0
            || self.created_at_ms == 0
            || self.updated_at_ms < self.created_at_ms
        {
            return Err(ProjectError::Invalid("project"));
        }
        self.check_timeline()?;
        let mut milestone_ids = BTreeSet::new();
        for milestone in &self.milestones {
            milestone.validate()?;
            if !milestone_ids.insert(&milestone.id) {
                return Err(ProjectError::Invalid("project milestone"));
            }
        }
        for (key, membership) in &self.memberships {
            membership.validate()?;
            if key != &membership.coordinate() {
                return Err(ProjectError::Invalid("project membership"));
            }
        }
        if self.health_updates.len() > MAX_PROJECT_HEALTH_UPDATES {
            return Err(ProjectError::Invalid("project health update limit"));
        }
        let mut update_ids = BTreeSet::new();
        for update in &self.health_updates {
            update.validate()?;
            if !update_ids.insert(&update.id) {
                return Err(ProjectError::Invalid("project health update"));
            }
        }
        Ok(())
    }

    fn check_timeline(&self) -> Result<(), ProjectError> {
        if self
            .start_date
            .as_ref()
            .zip(self.target_date.as_ref())
            .is_some_and(|(start, target)| target < start)
        {
            return Err(ProjectError::Invalid("project"));
        }
        if self.milestones.len() > MAX_PROJECT_MILESTONES {
            return Err(ProjectError::Invalid("project milestone limit"));
        }
        if self.milestones.iter().any(|milestone| {
            self.start_date.as_ref().is_some_and(|start| &milestone.date < start)
                || self.target_date.as_ref().is_some_and(|target| &milestone.date > target)
        }) {
            return Err(ProjectError::Invalid("project milestone"));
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
pub struct ProjectInput {
    pub parent: String,
    pub project_id: String,
    pub expected_revision: u64,
    pub can_edit: bool,
    pub now: u64,
    pub intent: ProjectIntent,
}

fn check_identity(parent: &str, project_id: &str) -> Result<(), ProjectError> {
    if !valid_project_id(project_id) || parent.trim().is_empty() || parent.len() > 128 {
        return Err(ProjectError::Invalid("project"));
    }
    Ok(())
}

fn check_details(
    name: Option<&str>,
    outcome: Option<&str>,
    lead: Option<&str>,
    start: Option<&str>,
    target: Option<&str>,
) -> Result<(), ProjectError> {
    if name.is_some_and(|value| !valid_name(value))
        || outcome.is_some_and(|value| value.trim().is_empty() || value.len() > 4096)
        || lead.is_some_and(|value| value.trim().is_empty() || value.len() > 256)
        || !valid_date_range(start, target)
    {
        return Err(ProjectError::Invalid("project"));
    }
    Ok(())
}

impl ProjectMilestone {
    fn validate(&self) -> Result<(), ProjectError> {
        if !valid_id(&self.id) || !valid_name(&self.name) || !valid_date(&self.date) {
            return Err(ProjectError::Invalid("project milestone"));
        }
        Ok(())
    }
}

impl ProjectMembership {
    fn validate(&self) -> Result<(), ProjectError> {
        if !valid_board_id(&self.board_id)
            || !valid_issue_id(&self.issue_id)
            || !valid_date_range(self.planned_start_date.as_deref(), self.planned_target_date.as_deref())
        {
            return Err(ProjectError::Invalid("project membership"));
        }
        Ok(())
    }
}

impl ProjectHealthUpdate {
    fn validate(&self) -> Result<(), ProjectError> {
        if !valid_id(&self.id)
            || self.author.trim().is_empty()
            || self.author.len() > 256
            || self.explanation.trim().is_empty()
            || self.explanation.len() > 4096
            || !valid_date(&self.occurred_on)
            || self.created_at_ms == 0
        {
            return Err(ProjectError::Invalid("project health update"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectCommand(ProjectInput);

impl TryFrom<ProjectInput> for ProjectCommand {
    type Error = ProjectError;

    fn try_from(input: ProjectInput) -> Result<Self, Self::Error> {
        if !input.can_edit {
            return Err(ProjectError::Denied);
        }
        check_identity(&input.parent, &input.project_id)?;
        match &input.intent {
            ProjectIntent::Create(create) => {
                if input.expected_revision != 0 {
                    return Err(ProjectError::RevisionConflict);
                }
                if !valid_board_id(&create.home_board_id) || input.now == 0 {
                    return Err(ProjectError::Invalid("project"));
                }
                check_details(
                    Some(&create.name),
                    Some(&create.outcome),
                    Some(&create.lead_id),
                    create.start_date.as_deref(),
                    create.target_date.as_deref(),
                )?;
            }
            ProjectIntent::UpdateDetails {
                name,
                outcome,
                lead_id,
                start_date,
                target_date,
            } => {
                check_details(
                    name.as_deref(),
                    outcome.as_deref(),
                    lead_id.as_deref(),
                    start_date.as_ref().and_then(Option::as_deref),
                    target_date.as_ref().and_then(Option::as_deref),
                )?;
            }
            ProjectIntent::LinkMemberships { memberships } => {
                for membership in memberships {
                    membership.validate()?;
                }
            }
            ProjectIntent::UnlinkMembership { board_id, issue_id } => {
                if !valid_board_id(board_id) || !valid_issue_id(issue_id) {
                    return Err(ProjectError::Invalid("project membership"));
                }
            }
            ProjectIntent::SaveMilestone { milestone } => milestone.validate()?,
            ProjectIntent::RemoveMilestone { milestone_id } => {
                if !valid_id(milestone_id) {
                    return Err(ProjectError::Invalid("project milestone"));
                }
            }
            ProjectIntent::PostHealthUpdate { update } => update.validate()?,
            ProjectIntent::SetLifecycle { .. } => {}
        }
        Ok(Self(input))
    }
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
        &self.0.parent
    }

    fn decide(state: Active<ProjectState>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let command = &command.0;
        let (project, operation) = match &command.intent {
            ProjectIntent::Create(create) => {
                if state.projects.contains_key(&command.project_id) {
                    return Err(ProjectError::AlreadyExists);
                }
                let project = Project {
                    parent: command.parent.clone(),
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
                (project, "created")
            }
            intent => {
                let current = state.projects.get(&command.project_id).ok_or(ProjectError::Missing)?;
                if current.parent != command.parent {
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
                        project.check_timeline()?;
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
                        if project.health_updates.len() >= MAX_PROJECT_HEALTH_UPDATES {
                            return Err(ProjectError::Invalid("project health update limit"));
                        }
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
                        project.check_timeline()?;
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

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        if event.event_type != PROJECTS_EVENT_TYPE {
            return Ok(None);
        }
        serde_json::from_slice(event.payload).map(Some)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ProjectState {
    projects: BTreeMap<String, Project>,
}

impl ProjectState {
    pub fn into_projects(self) -> impl Iterator<Item = Project> {
        self.projects.into_values()
    }

    pub fn project(&self, id: &str) -> Option<&Project> {
        self.projects.get(id)
    }
}

impl Evolve<ProjectEvent> for ProjectState {
    type Error = ProjectError;

    fn evolve(self, event: &ProjectEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        let project = &event.project;
        if event.operation.trim().is_empty() || event.operation.len() > 64 {
            return Err(ProjectError::Invalid("project event"));
        }
        project.validate()?;
        match state.projects.get(&project.id) {
            Some(current)
                if current.parent == project.parent && current.revision.checked_add(1) == Some(project.revision) => {}
            None if project.revision == 1 => {}
            _ => return Err(ProjectError::Invalid("project event revision")),
        }
        state.projects.insert(project.id.clone(), project.clone());
        Ok(state)
    }
}

impl Terminal for ProjectState {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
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

pub fn valid_project_id(value: &str) -> bool {
    valid_prefixed_ulid(value, "bpr_")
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

fn valid_date_range(start: Option<&str>, target: Option<&str>) -> bool {
    start.is_none_or(valid_date)
        && target.is_none_or(valid_date)
        && start.zip(target).is_none_or(|(start, target)| start <= target)
}

fn valid_date(value: &str) -> bool {
    value.len() == 10 && chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok()
}

#[cfg(test)]
mod tests;
