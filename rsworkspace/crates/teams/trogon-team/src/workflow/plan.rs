use std::collections::{BTreeMap, BTreeSet};

use super::WorkflowError;
use super::domain::{Dependency, JobPlan, PanelDef, RequestId, StepDef};

impl JobPlan {
    pub fn new(request_id: RequestId, steps: Vec<StepDef>, panels: Vec<PanelDef>) -> Result<Self, WorkflowError> {
        let plan = Self {
            request_id,
            steps,
            panels,
        };
        validate_plan(&plan)?;
        Ok(plan)
    }
}

pub(super) fn validate_plan(plan: &JobPlan) -> Result<(), WorkflowError> {
    if plan.steps.is_empty() && plan.panels.is_empty() {
        return Err(WorkflowError::InvalidPlan);
    }

    let mut step_ids = BTreeSet::new();
    for step in &plan.steps {
        if !step_ids.insert(step.id.clone()) {
            return Err(WorkflowError::InvalidPlan);
        }
    }

    let mut panel_ids = BTreeSet::new();
    for panel in &plan.panels {
        if !panel_ids.insert(panel.id.clone()) {
            return Err(WorkflowError::InvalidPlan);
        }
        let mut reviewers = BTreeSet::new();
        for reviewer in &panel.required_reviewers {
            if !reviewers.insert(reviewer.clone()) {
                return Err(WorkflowError::InvalidPlan);
            }
        }
        if reviewers.is_empty() || panel.quorum.get() as usize > reviewers.len() {
            return Err(WorkflowError::InvalidPlan);
        }
    }

    let known = plan.known_nodes();
    for step in &plan.steps {
        for dependency in &step.depends_on {
            if !known.contains(dependency) {
                return Err(WorkflowError::UnknownDependency);
            }
        }
    }
    for panel in &plan.panels {
        for dependency in &panel.depends_on {
            if !known.contains(dependency) {
                return Err(WorkflowError::UnknownDependency);
            }
        }
    }

    detect_cycle(plan)?;
    Ok(())
}

fn detect_cycle(plan: &JobPlan) -> Result<(), WorkflowError> {
    let mut adjacency: BTreeMap<Dependency, Vec<Dependency>> = BTreeMap::new();
    let mut indegree: BTreeMap<Dependency, usize> = BTreeMap::new();

    for node in plan.known_nodes() {
        adjacency.insert(node.clone(), Vec::new());
        indegree.insert(node, 0);
    }

    let mut add_edge = |from: Dependency, to: Dependency| {
        if let Some(degree) = indegree.get_mut(&to) {
            *degree += 1;
        }
        if let Some(edges) = adjacency.get_mut(&from) {
            edges.push(to);
        }
    };

    for step in &plan.steps {
        let to = Dependency::Step(step.id.clone());
        for dependency in &step.depends_on {
            add_edge(dependency.clone(), to.clone());
        }
    }
    for panel in &plan.panels {
        let to = Dependency::Panel(panel.id.clone());
        for dependency in &panel.depends_on {
            add_edge(dependency.clone(), to.clone());
        }
    }

    let mut ready: Vec<Dependency> = indegree
        .iter()
        .filter(|&(_, degree)| *degree == 0)
        .map(|(node, _)| node.clone())
        .collect();
    let mut seen = 0usize;
    while let Some(node) = ready.pop() {
        seen += 1;
        if let Some(edges) = adjacency.get(&node) {
            for next in edges {
                if let Some(degree) = indegree.get_mut(next) {
                    *degree = degree.saturating_sub(1);
                    if *degree == 0 {
                        ready.push(next.clone());
                    }
                }
            }
        }
    }

    if seen != indegree.len() {
        return Err(WorkflowError::CyclicPlan);
    }
    Ok(())
}
