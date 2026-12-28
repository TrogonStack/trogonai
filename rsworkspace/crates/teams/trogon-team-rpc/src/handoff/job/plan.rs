use super::super::opaque;
use std::collections::BTreeSet;
use std::num::NonZeroU32;

use trogon_team::{AgentId, Dependency, JobPlan, PanelDef, PanelId, RequestId, StepDef, StepId};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams as wire;

pub(super) fn map_plan(plan: wire::JobPlan) -> Result<JobPlan, Error> {
    // Bound both the opening batch and the eventual response with all reviews.
    if plan.steps.len() + plan.panels.len() > 64
        || plan
            .panels
            .iter()
            .map(|panel| panel.required_reviewer_ids.len())
            .sum::<usize>()
            > 128
    {
        return Err(Error::InvalidInput);
    }
    let request_id = RequestId::new(plan.request_id.filter(|s| opaque(s)).ok_or(Error::InvalidInput)?)
        .map_err(|_| Error::InvalidInput)?;
    let steps = plan
        .steps
        .into_iter()
        .map(|step| {
            Ok(StepDef {
                id: StepId::new(step.step_id.filter(|s| opaque(s)).ok_or(Error::InvalidInput)?)
                    .map_err(|_| Error::InvalidInput)?,
                assignee: AgentId::new(
                    step.assignee_agent_id
                        .filter(|s| opaque(s))
                        .ok_or(Error::InvalidInput)?,
                )
                .map_err(|_| Error::InvalidInput)?,
                depends_on: step
                    .depends_on
                    .into_iter()
                    .map(map_dependency)
                    .collect::<Result<Vec<_>, _>>()?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let panels = plan
        .panels
        .into_iter()
        .map(|panel| {
            let quorum = NonZeroU32::new(panel.quorum.ok_or(Error::InvalidInput)?).ok_or(Error::InvalidInput)?;
            Ok(PanelDef {
                id: PanelId::new(panel.panel_id.filter(|s| opaque(s)).ok_or(Error::InvalidInput)?)
                    .map_err(|_| Error::InvalidInput)?,
                required_reviewers: panel
                    .required_reviewer_ids
                    .into_iter()
                    .map(|id| {
                        if !opaque(&id) {
                            return Err(Error::InvalidInput);
                        }
                        AgentId::new(id).map_err(|_| Error::InvalidInput)
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                quorum,
                depends_on: panel
                    .depends_on
                    .into_iter()
                    .map(map_dependency)
                    .collect::<Result<Vec<_>, _>>()?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    JobPlan::new(request_id, steps, panels).map_err(|_| Error::InvalidInput)
}

fn map_dependency(dependency: wire::JobDependency) -> Result<Dependency, Error> {
    match dependency.target {
        Some(wire::JobDependencyTarget::StepId(id)) if opaque(&id) => {
            Ok(Dependency::Step(StepId::new(id).map_err(|_| Error::InvalidInput)?))
        }
        Some(wire::JobDependencyTarget::PanelId(id)) if opaque(&id) => {
            Ok(Dependency::Panel(PanelId::new(id).map_err(|_| Error::InvalidInput)?))
        }
        _ => Err(Error::InvalidInput),
    }
}

pub(super) fn participants(plan: &JobPlan) -> BTreeSet<&str> {
    let mut ids = BTreeSet::new();
    for step in &plan.steps {
        ids.insert(step.assignee.as_str());
    }
    for panel in &plan.panels {
        for reviewer in &panel.required_reviewers {
            ids.insert(reviewer.as_str());
        }
    }
    ids
}

pub(super) fn encode_plan(plan: &JobPlan) -> wire::JobPlan {
    wire::JobPlan {
        request_id: Some(plan.request_id.as_str().to_owned()),
        steps: plan
            .steps
            .iter()
            .map(|step| wire::JobStepDef {
                step_id: Some(step.id.as_str().to_owned()),
                assignee_agent_id: Some(step.assignee.as_str().to_owned()),
                depends_on: step.depends_on.iter().map(encode_dependency).collect(),
            })
            .collect(),
        panels: plan
            .panels
            .iter()
            .map(|panel| wire::JobPanelDef {
                panel_id: Some(panel.id.as_str().to_owned()),
                required_reviewer_ids: panel
                    .required_reviewers
                    .iter()
                    .map(|id| id.as_str().to_owned())
                    .collect(),
                quorum: Some(panel.quorum.get()),
                depends_on: panel.depends_on.iter().map(encode_dependency).collect(),
            })
            .collect(),
    }
}

fn encode_dependency(dependency: &Dependency) -> wire::JobDependency {
    wire::JobDependency {
        target: Some(match dependency {
            Dependency::Step(id) => wire::JobDependencyTarget::StepId(id.as_str().to_owned()),
            Dependency::Panel(id) => wire::JobDependencyTarget::PanelId(id.as_str().to_owned()),
        }),
    }
}
