use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use super::WorkflowError;

macro_rules! opaque_id {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self, WorkflowError> {
                let value = value.into();
                if value.is_empty() {
                    return Err(WorkflowError::InvalidId);
                }
                Ok(Self(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
    };
}

opaque_id!(JobId);
opaque_id!(StepId);
opaque_id!(PanelId);
opaque_id!(AgentId);
opaque_id!(ResultId);
opaque_id!(ReviewId);
opaque_id!(EvidenceRef);
opaque_id!(RequestId);

/// Edge target in the admitted job DAG.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id")]
pub enum Dependency {
    Step(StepId),
    Panel(PanelId),
}

/// Pipeline step with a stable Agent assignment and prerequisite barriers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepDef {
    pub id: StepId,
    pub assignee: AgentId,
    pub depends_on: Vec<Dependency>,
}

/// Independent review panel with required Agents and a quorum.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelDef {
    pub id: PanelId,
    pub required_reviewers: Vec<AgentId>,
    pub quorum: NonZeroU32,
    pub depends_on: Vec<Dependency>,
}

/// Immutable control plan admitted with the job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobPlan {
    pub request_id: RequestId,
    pub steps: Vec<StepDef>,
    pub panels: Vec<PanelDef>,
}

impl JobPlan {
    pub fn step(&self, id: &StepId) -> Option<&StepDef> {
        self.steps.iter().find(|step| &step.id == id)
    }

    pub fn panel(&self, id: &PanelId) -> Option<&PanelDef> {
        self.panels.iter().find(|panel| &panel.id == id)
    }

    pub fn step_index(&self) -> BTreeMap<&StepId, &StepDef> {
        self.steps.iter().map(|step| (&step.id, step)).collect()
    }

    pub fn panel_index(&self) -> BTreeMap<&PanelId, &PanelDef> {
        self.panels.iter().map(|panel| (&panel.id, panel)).collect()
    }

    pub fn known_nodes(&self) -> BTreeSet<Dependency> {
        let mut nodes = BTreeSet::new();
        for step in &self.steps {
            nodes.insert(Dependency::Step(step.id.clone()));
        }
        for panel in &self.panels {
            nodes.insert(Dependency::Panel(panel.id.clone()));
        }
        nodes
    }
}

/// Tenant, project, team and job that identify one workflow stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobScope {
    pub tenant_id: String,
    pub project_id: String,
    pub team_id: String,
    pub job_id: JobId,
}

impl JobScope {
    pub fn new(
        tenant_id: impl Into<String>,
        project_id: impl Into<String>,
        team_id: impl Into<String>,
        job_id: JobId,
    ) -> Result<Self, WorkflowError> {
        let tenant_id = tenant_id.into();
        let project_id = project_id.into();
        let team_id = team_id.into();
        if tenant_id.is_empty() || project_id.is_empty() || team_id.is_empty() {
            return Err(WorkflowError::InvalidScope);
        }
        Ok(Self {
            tenant_id,
            project_id,
            team_id,
            job_id,
        })
    }
}

/// Stream key for one job's pipeline and review history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowStreamId {
    scope: JobScope,
    key: String,
}

impl WorkflowStreamId {
    pub fn scope(&self) -> &JobScope {
        &self.scope
    }
}

impl TryFrom<JobScope> for WorkflowStreamId {
    type Error = WorkflowError;

    fn try_from(scope: JobScope) -> Result<Self, Self::Error> {
        if scope.tenant_id.is_empty()
            || scope.project_id.is_empty()
            || scope.team_id.is_empty()
            || scope.job_id.as_str().is_empty()
        {
            return Err(WorkflowError::InvalidScope);
        }
        let key = format!(
            "workflow:{}:{}:{}:{}:{}{}{}{}",
            scope.tenant_id.len(),
            scope.project_id.len(),
            scope.team_id.len(),
            scope.job_id.as_str().len(),
            scope.tenant_id,
            scope.project_id,
            scope.team_id,
            scope.job_id.as_str(),
        );
        Ok(Self { scope, key })
    }
}

impl AsRef<str> for WorkflowStreamId {
    fn as_ref(&self) -> &str {
        &self.key
    }
}

impl std::fmt::Display for WorkflowStreamId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.key)
    }
}
