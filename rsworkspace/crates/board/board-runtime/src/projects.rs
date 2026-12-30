//! Tenant-scoped project state and permission-filtered reads across boards.

use crate::issue_relationships::BoardCallers;
use crate::{
    Store,
    access::{AccessError, Caller},
    board_id,
    clock::clock_ms,
};
use anyhow::{Result, ensure};
use board_domain::board::{Board, Permission};
use board_domain::issue::{Issue, IssueStatus};
use board_domain::project::{
    CreateProject, Project, ProjectCommand, ProjectError, ProjectHealth, ProjectHealthUpdate, ProjectIntent,
    ProjectLifecycle, ProjectMembership, ProjectMilestone, ProjectProgress, ProjectState,
};
use std::collections::BTreeMap;
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit, DecisionError, ReplayError};

pub use board_domain::project::{
    PROJECT_CALCULATION_SCOPE_VISIBLE_MEMBERS, ProjectHealth as Health, ProjectLifecycle as Lifecycle,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectMemberView {
    pub board_id: String,
    pub issue_id: String,
    pub number: u64,
    pub title: String,
    pub status: IssueStatus,
    pub workflow_step_id: Option<String>,
    pub planned_start_date: Option<String>,
    pub planned_target_date: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectView {
    pub project: Project,
    pub can_edit: bool,
    pub members: Vec<ProjectMemberView>,
    pub progress: ProjectProgress,
}

#[derive(Clone, Debug)]
pub struct NewProject {
    pub id: Option<String>,
    pub home_board_id: String,
    pub name: String,
    pub outcome: String,
    pub lead_id: String,
    pub start_date: Option<String>,
    pub target_date: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ProjectDetailsUpdate {
    pub name: Option<String>,
    pub outcome: Option<String>,
    pub lead_id: Option<String>,
    pub start_date: Option<Option<String>>,
    pub target_date: Option<Option<String>>,
}

#[derive(Clone, Debug)]
pub struct MembershipRequest {
    pub board_id: String,
    pub issue_id: String,
    pub planned_start_date: Option<String>,
    pub planned_target_date: Option<String>,
}

#[derive(Clone, Copy, Debug)]
struct Rights {
    can_view: bool,
    can_edit: bool,
}

impl Store {
    async fn project_state(&self) -> Result<ProjectState> {
        self.tenant_store()
            .projects
            .state::<ProjectState, board_domain::project::ProjectEvent>(self.parent())
            .await
    }

    async fn run_project_command(&self, command: &ProjectCommand) -> Result<Option<Project>> {
        let store = self.tenant_store().projects.store()?;
        let result = Box::pin(
            CommandExecution::new(&store, command)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .execute(),
        )
        .await;
        match result {
            Ok(executed) => Ok(executed.state().project(&command.project_id).cloned()),
            Err(CommandError::Decision(DecisionError::Decide(ProjectError::Unchanged))) => Ok(None),
            Err(
                CommandError::Decision(DecisionError::Decide(error) | DecisionError::Evolve(error))
                | CommandError::Replay(ReplayError::Evolve(error)),
            ) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }

    fn can_manage_board(board: &Board, caller: &Caller) -> bool {
        caller.access.role_cap.contains(&Permission::Manage)
            && caller
                .access
                .delegated_cap
                .as_ref()
                .is_none_or(|cap| cap.contains(&Permission::Manage))
            && board
                .resolve_board(&caller.access)
                .permissions
                .contains(&Permission::Manage)
    }

    fn has_board_access(board: &Board, caller: &Caller) -> bool {
        board
            .access_summary(&caller.access)
            .values()
            .any(|permissions| permissions.contains(&Permission::Read))
    }

    async fn project_rights(&self, callers: &impl BoardCallers, viewer: &Caller, project: &Project) -> Result<Rights> {
        ensure!(project.parent == self.parent(), ProjectError::TenantMismatch);
        let home_caller = callers.caller(&project.home_board_id).await?;
        let home_board = match &home_caller {
            Some(_) => self
                .for_board(&project.home_board_id)
                .await?
                .board_state(&project.home_board_id)
                .await
                .ok(),
            None => None,
        };
        let has_home_access = home_caller
            .as_ref()
            .zip(home_board.as_ref())
            .is_some_and(|(caller, board)| Self::has_board_access(board, caller));
        let is_lead = home_caller
            .as_ref()
            .is_some_and(|caller| caller.actor() == project.lead_id && viewer.actor() == caller.actor());
        let can_manage = home_caller
            .as_ref()
            .zip(home_board.as_ref())
            .is_some_and(|(caller, board)| Self::can_manage_board(board, caller));
        Ok(Rights {
            can_view: has_home_access,
            can_edit: has_home_access && (is_lead || can_manage),
        })
    }

    async fn require_project_view(
        &self,
        callers: &impl BoardCallers,
        viewer: &Caller,
        project_id: &str,
    ) -> Result<(Project, Rights)> {
        ensure!(
            board_domain::project::valid_project_id(project_id),
            ProjectError::Invalid("project id")
        );
        let project = self
            .project_state()
            .await?
            .project(project_id)
            .cloned()
            .ok_or(ProjectError::Missing)?;
        let rights = self.project_rights(callers, viewer, &project).await?;
        ensure!(rights.can_view, ProjectError::Missing);
        Ok((project, rights))
    }

    async fn member_views(&self, callers: &impl BoardCallers, project: &Project) -> Result<Vec<ProjectMemberView>> {
        let mut by_board = BTreeMap::<String, Vec<&ProjectMembership>>::new();
        for membership in project.memberships.values() {
            by_board
                .entry(membership.board_id.clone())
                .or_default()
                .push(membership);
        }
        let mut members = Vec::new();
        for (board, memberships) in by_board {
            let target = self.for_board(&board).await?;
            if target.parent() != project.parent {
                continue;
            }
            let Some(caller) = callers.caller(&board).await? else {
                continue;
            };
            let ids = memberships
                .iter()
                .map(|membership| membership.issue_id.as_str())
                .collect::<Vec<_>>();
            let Ok(issues) = target.visible_relationship_issues(&board, &caller, &ids).await else {
                continue;
            };
            for issue in issues {
                let Some(membership) = project.memberships.get(&ProjectMembership::key(&board, &issue.id)) else {
                    continue;
                };
                members.push(member_view(membership, &issue));
            }
        }
        members.sort_by(|a, b| (&a.board_id, a.number, &a.issue_id).cmp(&(&b.board_id, b.number, &b.issue_id)));
        Ok(members)
    }

    async fn project_view_with_rights(
        &self,
        callers: &impl BoardCallers,
        mut project: Project,
        rights: Rights,
    ) -> Result<ProjectView> {
        let members = self.member_views(callers, &project).await?;
        let visible = members
            .iter()
            .map(|member| ProjectMembership::key(&member.board_id, &member.issue_id))
            .collect::<std::collections::BTreeSet<_>>();
        project.memberships.retain(|key, _| visible.contains(key));
        let progress = project.progress(members.iter().map(|member| &member.status));
        Ok(ProjectView {
            project,
            can_edit: rights.can_edit,
            members,
            progress,
        })
    }

    pub async fn list_projects(&self, callers: &impl BoardCallers, viewer: &Caller) -> Result<Vec<ProjectView>> {
        let state = self.project_state().await?;
        let mut views = Vec::new();
        for project in state.projects.into_values() {
            let rights = self.project_rights(callers, viewer, &project).await?;
            if rights.can_view {
                views.push(self.project_view_with_rights(callers, project, rights).await?);
            }
        }
        Ok(views)
    }

    pub async fn get_project(
        &self,
        callers: &impl BoardCallers,
        viewer: &Caller,
        project_id: &str,
    ) -> Result<ProjectView> {
        let (project, rights) = self.require_project_view(callers, viewer, project_id).await?;
        self.project_view_with_rights(callers, project, rights).await
    }

    pub async fn create_project(
        &self,
        callers: &impl BoardCallers,
        viewer: &Caller,
        request: NewProject,
    ) -> Result<ProjectView> {
        board_id(&request.home_board_id)?;
        let home = self.for_board(&request.home_board_id).await?;
        let caller = callers
            .caller(&request.home_board_id)
            .await?
            .ok_or(AccessError::Denied)?;
        let board = home.board_state(&request.home_board_id).await?;
        ensure!(home.parent() == self.parent(), ProjectError::TenantMismatch);
        ensure!(
            viewer.actor() == caller.actor() && Self::can_manage_board(&board, &caller),
            AccessError::Denied
        );
        let id = match request.id {
            Some(id) => {
                ensure!(
                    board_domain::project::valid_project_id(&id),
                    ProjectError::Invalid("project id")
                );
                id
            }
            None => format!("bpr_{}", ulid::Ulid::generate().to_string().to_ascii_lowercase()),
        };
        let create = CreateProject {
            home_board_id: request.home_board_id,
            name: request.name,
            outcome: request.outcome,
            lead_id: request.lead_id,
            start_date: request.start_date,
            target_date: request.target_date,
        };
        if let Some(existing) = self.project_state().await?.project(&id).cloned() {
            let same = existing.home_board_id == create.home_board_id
                && existing.name == create.name
                && existing.outcome == create.outcome
                && existing.lead_id == create.lead_id
                && existing.start_date == create.start_date
                && existing.target_date == create.target_date;
            ensure!(same, ProjectError::AlreadyExists);
            return self.get_project(callers, viewer, &id).await;
        }
        let command = ProjectCommand {
            parent: self.parent().to_owned(),
            project_id: id.clone(),
            expected_revision: 0,
            actor: viewer.actor(),
            can_edit: true,
            now: clock_ms()?,
            intent: ProjectIntent::Create(create),
        };
        self.run_project_command(&command).await?;
        self.get_project(callers, viewer, &id).await
    }

    pub async fn update_project(
        &self,
        callers: &impl BoardCallers,
        viewer: &Caller,
        project_id: &str,
        expected_revision: u64,
        update: ProjectDetailsUpdate,
    ) -> Result<ProjectView> {
        let (project, rights) = self.require_project_view(callers, viewer, project_id).await?;
        ensure!(rights.can_edit, AccessError::Denied);
        let command = ProjectCommand {
            parent: project.parent,
            project_id: project_id.into(),
            expected_revision,
            actor: viewer.actor(),
            can_edit: true,
            now: clock_ms()?,
            intent: ProjectIntent::UpdateDetails {
                name: update.name,
                outcome: update.outcome,
                lead_id: update.lead_id,
                start_date: update.start_date,
                target_date: update.target_date,
            },
        };
        self.run_project_command(&command).await?;
        self.get_project(callers, viewer, project_id).await
    }

    pub async fn link_project_issues(
        &self,
        callers: &impl BoardCallers,
        viewer: &Caller,
        project_id: &str,
        expected_revision: u64,
        requests: Vec<MembershipRequest>,
    ) -> Result<ProjectView> {
        let (project, rights) = self.require_project_view(callers, viewer, project_id).await?;
        ensure!(rights.can_edit, AccessError::Denied);
        let now = clock_ms()?;
        let mut memberships = BTreeMap::new();
        for request in requests {
            board_id(&request.board_id)?;
            let target = self.for_board(&request.board_id).await?;
            ensure!(target.parent() == project.parent, ProjectError::TenantMismatch);
            let caller = callers.caller(&request.board_id).await?.ok_or(ProjectError::Missing)?;
            let issue_id = target
                .readable_issue_id(&request.board_id, &caller, &request.issue_id)
                .await?;
            let membership = ProjectMembership {
                board_id: request.board_id,
                issue_id,
                planned_start_date: request.planned_start_date,
                planned_target_date: request.planned_target_date,
                linked_at_ms: now,
            };
            memberships.insert(membership.coordinate(), membership);
        }
        let command = ProjectCommand {
            parent: project.parent,
            project_id: project_id.into(),
            expected_revision,
            actor: viewer.actor(),
            can_edit: true,
            now,
            intent: ProjectIntent::LinkMemberships {
                memberships: memberships.into_values().collect(),
            },
        };
        self.run_project_command(&command).await?;
        self.get_project(callers, viewer, project_id).await
    }

    pub async fn unlink_project_issue(
        &self,
        callers: &impl BoardCallers,
        viewer: &Caller,
        project_id: &str,
        expected_revision: u64,
        board_id_to_unlink: &str,
        issue_id: &str,
    ) -> Result<ProjectView> {
        let (project, rights) = self.require_project_view(callers, viewer, project_id).await?;
        ensure!(rights.can_edit, AccessError::Denied);
        board_id(board_id_to_unlink)?;
        let target = self.for_board(board_id_to_unlink).await?;
        ensure!(target.parent() == project.parent, ProjectError::TenantMismatch);
        let caller = callers.caller(board_id_to_unlink).await?.ok_or(ProjectError::Missing)?;
        let issue_id = target.readable_issue_id(board_id_to_unlink, &caller, issue_id).await?;
        let command = ProjectCommand {
            parent: project.parent,
            project_id: project_id.into(),
            expected_revision,
            actor: viewer.actor(),
            can_edit: true,
            now: clock_ms()?,
            intent: ProjectIntent::UnlinkMembership {
                board_id: board_id_to_unlink.into(),
                issue_id,
            },
        };
        self.run_project_command(&command).await?;
        self.get_project(callers, viewer, project_id).await
    }

    pub async fn post_project_health(
        &self,
        callers: &impl BoardCallers,
        viewer: &Caller,
        project_id: &str,
        expected_revision: u64,
        request: NewHealthUpdate,
    ) -> Result<ProjectView> {
        let (project, rights) = self.require_project_view(callers, viewer, project_id).await?;
        ensure!(rights.can_edit, AccessError::Denied);
        let update = ProjectHealthUpdate {
            id: request.id,
            author: viewer.actor(),
            health: request.health,
            explanation: request.explanation,
            occurred_on: request.occurred_on,
            created_at_ms: clock_ms()?,
        };
        let command = ProjectCommand {
            parent: project.parent,
            project_id: project_id.into(),
            expected_revision,
            actor: viewer.actor(),
            can_edit: true,
            now: clock_ms()?,
            intent: ProjectIntent::PostHealthUpdate { update },
        };
        self.run_project_command(&command).await?;
        self.get_project(callers, viewer, project_id).await
    }

    pub async fn set_project_lifecycle(
        &self,
        callers: &impl BoardCallers,
        viewer: &Caller,
        project_id: &str,
        expected_revision: u64,
        lifecycle: ProjectLifecycle,
    ) -> Result<ProjectView> {
        let (project, rights) = self.require_project_view(callers, viewer, project_id).await?;
        ensure!(rights.can_edit, AccessError::Denied);
        let command = ProjectCommand {
            parent: project.parent,
            project_id: project_id.into(),
            expected_revision,
            actor: viewer.actor(),
            can_edit: true,
            now: clock_ms()?,
            intent: ProjectIntent::SetLifecycle { lifecycle },
        };
        self.run_project_command(&command).await?;
        self.get_project(callers, viewer, project_id).await
    }

    pub async fn save_project_milestone(
        &self,
        callers: &impl BoardCallers,
        viewer: &Caller,
        project_id: &str,
        expected_revision: u64,
        milestone: ProjectMilestone,
    ) -> Result<ProjectView> {
        let (project, rights) = self.require_project_view(callers, viewer, project_id).await?;
        ensure!(rights.can_edit, AccessError::Denied);
        let command = ProjectCommand {
            parent: project.parent,
            project_id: project_id.into(),
            expected_revision,
            actor: viewer.actor(),
            can_edit: true,
            now: clock_ms()?,
            intent: ProjectIntent::SaveMilestone { milestone },
        };
        self.run_project_command(&command).await?;
        self.get_project(callers, viewer, project_id).await
    }

    pub async fn delete_project_milestone(
        &self,
        callers: &impl BoardCallers,
        viewer: &Caller,
        project_id: &str,
        expected_revision: u64,
        milestone_id: &str,
    ) -> Result<ProjectView> {
        let (project, rights) = self.require_project_view(callers, viewer, project_id).await?;
        ensure!(rights.can_edit, AccessError::Denied);
        let command = ProjectCommand {
            parent: project.parent,
            project_id: project_id.into(),
            expected_revision,
            actor: viewer.actor(),
            can_edit: true,
            now: clock_ms()?,
            intent: ProjectIntent::RemoveMilestone {
                milestone_id: milestone_id.into(),
            },
        };
        self.run_project_command(&command).await?;
        self.get_project(callers, viewer, project_id).await
    }
}

#[derive(Clone, Debug)]
pub struct NewHealthUpdate {
    pub id: String,
    pub health: ProjectHealth,
    pub explanation: String,
    pub occurred_on: String,
}

fn member_view(membership: &ProjectMembership, issue: &Issue) -> ProjectMemberView {
    ProjectMemberView {
        board_id: membership.board_id.clone(),
        issue_id: issue.id.clone(),
        number: issue.number,
        title: issue.data.title.clone(),
        status: issue.data.status.clone(),
        workflow_step_id: issue.workflow_step_id.as_ref().map(ToString::to_string),
        planned_start_date: membership.planned_start_date.clone(),
        planned_target_date: membership.planned_target_date.clone(),
    }
}
