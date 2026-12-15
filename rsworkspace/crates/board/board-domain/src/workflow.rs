use crate::issue::{Issue, IssueStatus};
use crate::issue_status::StatusStepDescriptor;
use crate::workflow_step::{WorkflowBaseStatus, WorkflowStepId, WorkflowStepIdError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use trogonai_proto::issues::v1 as proto;

/// Reference ids with this prefix are owned by GitHub automation. The
/// public workflow API must not let clients clear or replace them.
pub const GITHUB_AUTOMATION_REFERENCE_PREFIX: &str = "github-automation:";
pub const GITHUB_AUTOMATION_REFERENCE_KIND: &str = "github_automation";

pub fn github_automation_reference_id(rule_id: &str, transition: &str) -> String {
    format!("{GITHUB_AUTOMATION_REFERENCE_PREFIX}{rule_id}:{transition}")
}

pub fn is_github_automation_reference_id(id: &str) -> bool {
    id.starts_with(GITHUB_AUTOMATION_REFERENCE_PREFIX)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowStep {
    pub id: WorkflowStepId,
    pub name: String,
    pub base_status: WorkflowBaseStatus,
    pub position: u32,
    pub retired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_id: Option<WorkflowStepId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowReference {
    pub id: String,
    pub kind: String,
    pub step_id: WorkflowStepId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workflow {
    pub revision: u64,
    pub steps: Vec<WorkflowStep>,
    pub defaults: BTreeMap<u32, WorkflowStepId>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub references: BTreeMap<String, WorkflowReference>,
}

impl Default for Workflow {
    fn default() -> Self {
        let steps = WorkflowBaseStatus::ALL
            .into_iter()
            .enumerate()
            .map(|(position, base)| WorkflowStep {
                id: WorkflowStepId::builtin(base),
                name: base.name().into(),
                base_status: base,
                position: position as u32,
                retired: false,
                replacement_id: None,
            })
            .collect::<Vec<_>>();
        let defaults = WorkflowBaseStatus::ALL
            .into_iter()
            .map(|base| (base.id(), WorkflowStepId::builtin(base)))
            .collect();
        Self {
            revision: 0,
            steps,
            defaults,
            references: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkflowUsage {
    pub issues: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetiredStep {
    pub step_id: WorkflowStepId,
    pub replacement_id: Option<WorkflowStepId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowTransition {
    pub workflow: Workflow,
    pub retired: Option<RetiredStep>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkflowIntent {
    CreateStep {
        step_id: WorkflowStepId,
        name: String,
        base_status: WorkflowBaseStatus,
        position: Option<u32>,
        make_default: bool,
    },
    UpdateStep {
        step_id: WorkflowStepId,
        name: Option<String>,
        position: Option<u32>,
        make_default: bool,
    },
    RetireStep {
        step_id: WorkflowStepId,
        replacement_id: Option<WorkflowStepId>,
        confirmed_issue_count: u64,
        confirmed_rule_count: u64,
    },
    SetReference {
        reference_id: String,
        kind: String,
        step_id: WorkflowStepId,
    },
    /// Replace a subsystem-owned set of references in one revision. `remove`
    /// names references the subsystem no longer owns; `set` is the complete
    /// desired state for the references it still owns.
    SyncReferences {
        remove: Vec<String>,
        set: Vec<WorkflowReference>,
    },
    ClearReference {
        reference_id: String,
    },
}

impl WorkflowIntent {
    pub fn step_id(&self) -> Option<&WorkflowStepId> {
        match self {
            Self::CreateStep { step_id, .. }
            | Self::UpdateStep { step_id, .. }
            | Self::RetireStep { step_id, .. }
            | Self::SetReference { step_id, .. } => Some(step_id),
            Self::SyncReferences { .. } | Self::ClearReference { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkflowError {
    #[error("workflow revision changed")]
    RevisionConflict,
    #[error("workflow step name is required")]
    InvalidName,
    #[error("an active workflow step already uses this name")]
    DuplicateName,
    #[error("workflow step position is required")]
    InvalidPosition,
    #[error("workflow step already exists")]
    StepExists,
    #[error("workflow step not found")]
    StepNotFound,
    #[error("workflow step is retired")]
    StepRetired,
    #[error("workflow step does not match the requested base status")]
    IncompatibleStep,
    #[error("workflow step has {issues} issues and {rules} rule references; select a replacement")]
    ReplacementRequired { issues: u64, rules: u64 },
    #[error("replacement must be an active step with the same base status")]
    IncompatibleReplacement,
    #[error(
        "workflow references changed: expected {expected_issues} issues and {expected_rules} rules, found {actual_issues} and {actual_rules}"
    )]
    ReferenceCountMismatch {
        expected_issues: u64,
        expected_rules: u64,
        actual_issues: u64,
        actual_rules: u64,
    },
    #[error("workflow mapping is ambiguous for {0}")]
    AmbiguousMapping(&'static str),
    #[error("invalid workflow reference")]
    InvalidReference,
    #[error("invalid workflow step id")]
    InvalidStepId,
    #[error("workflow state is invalid")]
    InvalidState,
}

impl From<WorkflowStepIdError> for WorkflowError {
    fn from(_: WorkflowStepIdError) -> Self {
        Self::InvalidStepId
    }
}

impl WorkflowBaseStatus {
    pub fn from_issue_status(status: &IssueStatus) -> Self {
        match status {
            IssueStatus::Backlog => Self::Backlog,
            IssueStatus::Todo => Self::Todo,
            IssueStatus::InProgress => Self::InProgress,
            IssueStatus::InReview => Self::InReview,
            IssueStatus::Done => Self::Done,
            IssueStatus::NotPlanned => Self::NotPlanned,
            IssueStatus::Duplicate { .. } => Self::Duplicate,
        }
    }

    pub fn to_issue_status(self, duplicate_target: Option<String>) -> Result<IssueStatus, WorkflowError> {
        Ok(match self {
            Self::Backlog => IssueStatus::Backlog,
            Self::Todo => IssueStatus::Todo,
            Self::InProgress => IssueStatus::InProgress,
            Self::InReview => IssueStatus::InReview,
            Self::Done => IssueStatus::Done,
            Self::NotPlanned => IssueStatus::NotPlanned,
            Self::Duplicate => IssueStatus::Duplicate {
                canonical: duplicate_target.ok_or(WorkflowError::IncompatibleStep)?,
            },
        })
    }
}

impl Workflow {
    pub fn active_steps(&self) -> Vec<&WorkflowStep> {
        let mut steps = self.steps.iter().filter(|step| !step.retired).collect::<Vec<_>>();
        steps.sort_by_key(|step| (step.position, step.id.as_str()));
        steps
    }

    pub fn step(&self, id: &WorkflowStepId) -> Option<&WorkflowStep> {
        self.steps.iter().find(|step| &step.id == id)
    }

    pub fn active_step(&self, id: &WorkflowStepId) -> Option<&WorkflowStep> {
        self.step(id).filter(|step| !step.retired)
    }

    pub fn default_for_base(&self, base: WorkflowBaseStatus) -> Option<&WorkflowStep> {
        self.defaults
            .get(&base.id())
            .and_then(|id| self.active_step(id))
            .filter(|step| step.base_status == base)
    }

    pub fn is_default(&self, id: &WorkflowStepId) -> bool {
        self.step(id)
            .is_some_and(|step| self.defaults.get(&step.base_status.id()) == Some(id))
    }

    pub fn reference_count(&self, id: &WorkflowStepId) -> u64 {
        self.references
            .values()
            .filter(|reference| &reference.step_id == id)
            .count() as u64
    }

    pub fn canonical_step_id(&self, id: &WorkflowStepId) -> Option<WorkflowStepId> {
        let mut current = id.clone();
        let mut seen = BTreeSet::new();
        loop {
            if !seen.insert(current.clone()) {
                return None;
            }
            let step = self.step(&current)?;
            if !step.retired {
                return Some(current);
            }
            current = step.replacement_id.clone()?;
        }
    }

    pub fn effective_step_id(&self, issue: &Issue) -> Option<WorkflowStepId> {
        if let Some(id) = &issue.workflow_step_id
            && let Some(resolved) = self.canonical_step_id(id)
            && self
                .active_step(&resolved)
                .is_some_and(|step| step.base_status == WorkflowBaseStatus::from_issue_status(&issue.data.status))
        {
            return Some(resolved);
        }
        self.default_for_base(WorkflowBaseStatus::from_issue_status(&issue.data.status))
            .map(|step| step.id.clone())
    }

    pub fn resolve_status(
        &self,
        base: WorkflowBaseStatus,
        current: Option<&WorkflowStepId>,
    ) -> Result<WorkflowStepId, WorkflowError> {
        if let Some(current) = current
            && let Some(resolved) = self.canonical_step_id(current)
            && self.active_step(&resolved).is_some_and(|step| step.base_status == base)
        {
            return Ok(resolved);
        }
        if let Some(default) = self.default_for_base(base) {
            return Ok(default.id.clone());
        }
        let mut matches = self.active_steps().into_iter().filter(|step| step.base_status == base);
        let first = matches.next().ok_or(WorkflowError::StepNotFound)?;
        if matches.next().is_some() {
            return Err(WorkflowError::AmbiguousMapping(base.name()));
        }
        Ok(first.id.clone())
    }

    pub fn resolve_explicit(
        &self,
        id: &WorkflowStepId,
        expected_base: Option<WorkflowBaseStatus>,
    ) -> Result<&WorkflowStep, WorkflowError> {
        let step = self.step(id).ok_or(WorkflowError::StepNotFound)?;
        if step.retired {
            return Err(WorkflowError::StepRetired);
        }
        if expected_base.is_some_and(|base| step.base_status != base) {
            return Err(WorkflowError::IncompatibleStep);
        }
        Ok(step)
    }

    pub fn resolve_transfer_step(
        &self,
        source_step_id: Option<&WorkflowStepId>,
        base: WorkflowBaseStatus,
        explicit_step_id: Option<&WorkflowStepId>,
    ) -> Result<WorkflowStepId, WorkflowError> {
        if let Some(explicit) = explicit_step_id {
            return Ok(self.resolve_explicit(explicit, Some(base))?.id.clone());
        }
        let Some(source) = source_step_id else {
            return self.resolve_status(base, None);
        };
        let Some(step) = self.step(source) else {
            return self.resolve_status(base, None);
        };
        if step.base_status != base {
            return Err(WorkflowError::AmbiguousMapping(base.name()));
        }
        if step.retired {
            let resolved = self
                .canonical_step_id(source)
                .ok_or(WorkflowError::AmbiguousMapping(base.name()))?;
            let resolved = self
                .active_step(&resolved)
                .ok_or(WorkflowError::AmbiguousMapping(base.name()))?;
            if resolved.base_status != base {
                return Err(WorkflowError::AmbiguousMapping(base.name()));
            }
            return Ok(resolved.id.clone());
        }
        Ok(source.clone())
    }

    pub fn step_descriptor(&self, id: &WorkflowStepId) -> Option<StatusStepDescriptor> {
        let id = self.canonical_step_id(id)?;
        let step = self.active_step(&id)?;
        Some(StatusStepDescriptor {
            id: step.id.to_string(),
            name: step.name.clone(),
            base_status: step.base_status.id(),
            category: step.base_status.category().into(),
            position: step.position,
        })
    }

    pub fn validate(&self) -> Result<(), WorkflowError> {
        if self.steps.is_empty() {
            return Err(WorkflowError::InvalidState);
        }
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        let mut active_positions = BTreeSet::new();
        let mut active_bases = BTreeSet::new();
        for step in &self.steps {
            if !ids.insert(step.id.clone())
                || WorkflowStepId::parse(step.id.as_str()).is_err()
                || step.name.trim().is_empty()
                || step.name.len() > 128
            {
                return Err(WorkflowError::InvalidState);
            }
            if let Some(replacement) = &step.replacement_id
                && (replacement == &step.id || self.step(replacement).is_none())
            {
                return Err(WorkflowError::InvalidState);
            }
            if !step.retired {
                if !names.insert(step.name.to_lowercase()) || !active_positions.insert(step.position) {
                    return Err(WorkflowError::InvalidState);
                }
                active_bases.insert(step.base_status);
            }
        }
        let active = self.active_steps();
        for (position, step) in active.iter().enumerate() {
            if step.position != position as u32 {
                return Err(WorkflowError::InvalidState);
            }
        }
        for base in WorkflowBaseStatus::ALL {
            let default = self
                .defaults
                .get(&base.id())
                .and_then(|id| self.active_step(id))
                .filter(|step| step.base_status == base)
                .ok_or(WorkflowError::InvalidState)?;
            if !active_bases.contains(&base) || !active.iter().any(|step| step.id == default.id) {
                return Err(WorkflowError::InvalidState);
            }
        }
        for reference in self.references.values() {
            if !valid_reference_id(&reference.id)
                || !valid_reference_kind(&reference.kind)
                || self.active_step(&reference.step_id).is_none()
            {
                return Err(WorkflowError::InvalidState);
            }
        }
        Ok(())
    }

    pub fn decide(
        &self,
        expected: u64,
        intent: WorkflowIntent,
        usage: WorkflowUsage,
    ) -> Result<WorkflowTransition, WorkflowError> {
        if expected != self.revision {
            return Err(WorkflowError::RevisionConflict);
        }
        let mut next = self.clone();
        let mut retired = None;
        match intent {
            WorkflowIntent::CreateStep {
                step_id,
                name,
                base_status,
                position,
                make_default,
            } => {
                let name = clean_name(name)?;
                if next.step(&step_id).is_some() {
                    return Err(WorkflowError::StepExists);
                }
                ensure_unique_name(&next, &name, None)?;
                let position = position.ok_or(WorkflowError::InvalidPosition)?;
                if position as usize > next.active_steps().len() {
                    return Err(WorkflowError::InvalidPosition);
                }
                next.steps.push(WorkflowStep {
                    id: step_id.clone(),
                    name,
                    base_status,
                    position,
                    retired: false,
                    replacement_id: None,
                });
                next.reposition(&step_id, position)?;
                if make_default {
                    next.defaults.insert(base_status.id(), step_id);
                }
            }
            WorkflowIntent::UpdateStep {
                step_id,
                name,
                position,
                make_default,
            } => {
                let current = next.active_step(&step_id).cloned().ok_or(WorkflowError::StepNotFound)?;
                if let Some(name) = name {
                    let name = clean_name(name)?;
                    ensure_unique_name(&next, &name, Some(&step_id))?;
                    next.step_mut(&step_id)?.name = name;
                }
                if let Some(position) = position {
                    if position as usize >= next.active_steps().len() {
                        return Err(WorkflowError::InvalidPosition);
                    }
                    next.reposition(&step_id, position)?;
                }
                if make_default {
                    next.defaults.insert(current.base_status.id(), step_id);
                }
            }
            WorkflowIntent::RetireStep {
                step_id,
                replacement_id,
                confirmed_issue_count,
                confirmed_rule_count,
            } => {
                let current = next.active_step(&step_id).cloned().ok_or(WorkflowError::StepNotFound)?;
                let actual_rules = next.reference_count(&step_id);
                if confirmed_issue_count != usage.issues || confirmed_rule_count != actual_rules {
                    return Err(WorkflowError::ReferenceCountMismatch {
                        expected_issues: confirmed_issue_count,
                        expected_rules: confirmed_rule_count,
                        actual_issues: usage.issues,
                        actual_rules,
                    });
                }
                let is_default = next.is_default(&step_id);
                let active_for_base = next
                    .active_steps()
                    .into_iter()
                    .filter(|step| step.base_status == current.base_status)
                    .count();
                let needs_replacement = usage.issues > 0 || actual_rules > 0 || is_default || active_for_base <= 1;
                if needs_replacement && replacement_id.is_none() {
                    return Err(WorkflowError::ReplacementRequired {
                        issues: usage.issues,
                        rules: actual_rules,
                    });
                }
                if let Some(replacement) = &replacement_id {
                    let replacement = next
                        .active_step(replacement)
                        .ok_or(WorkflowError::IncompatibleReplacement)?;
                    if replacement.id == step_id || replacement.base_status != current.base_status {
                        return Err(WorkflowError::IncompatibleReplacement);
                    }
                }
                if let Some(replacement) = &replacement_id {
                    for reference in next.references.values_mut() {
                        if reference.step_id == step_id {
                            reference.step_id = replacement.clone();
                        }
                    }
                }
                let step = next.step_mut(&step_id)?;
                step.retired = true;
                step.replacement_id = replacement_id.clone();
                if is_default {
                    next.defaults.insert(
                        current.base_status.id(),
                        replacement_id.clone().ok_or(WorkflowError::IncompatibleReplacement)?,
                    );
                }
                next.renumber_active();
                retired = Some(RetiredStep {
                    step_id,
                    replacement_id,
                });
            }
            WorkflowIntent::SetReference {
                reference_id,
                kind,
                step_id,
            } => {
                if !valid_reference_id(&reference_id)
                    || !valid_reference_kind(&kind)
                    || next.active_step(&step_id).is_none()
                {
                    return Err(WorkflowError::InvalidReference);
                }
                next.references.insert(
                    reference_id.clone(),
                    WorkflowReference {
                        id: reference_id,
                        kind,
                        step_id,
                    },
                );
            }
            WorkflowIntent::ClearReference { reference_id } => {
                if !valid_reference_id(&reference_id) {
                    return Err(WorkflowError::InvalidReference);
                }
                next.references.remove(&reference_id);
            }
            WorkflowIntent::SyncReferences { remove, set } => {
                let mut seen = BTreeSet::new();
                for reference_id in remove {
                    if !valid_reference_id(&reference_id) {
                        return Err(WorkflowError::InvalidReference);
                    }
                    next.references.remove(&reference_id);
                }
                for reference in set {
                    if !seen.insert(reference.id.clone())
                        || !valid_reference_id(&reference.id)
                        || !valid_reference_kind(&reference.kind)
                        || next.active_step(&reference.step_id).is_none()
                    {
                        return Err(WorkflowError::InvalidReference);
                    }
                    next.references.insert(reference.id.clone(), reference);
                }
            }
        }
        next.revision = self.revision.checked_add(1).ok_or(WorkflowError::InvalidState)?;
        next.validate()?;
        Ok(WorkflowTransition {
            workflow: next,
            retired,
        })
    }

    fn step_mut(&mut self, id: &WorkflowStepId) -> Result<&mut WorkflowStep, WorkflowError> {
        self.steps
            .iter_mut()
            .find(|step| &step.id == id)
            .ok_or(WorkflowError::StepNotFound)
    }

    fn reposition(&mut self, id: &WorkflowStepId, position: u32) -> Result<(), WorkflowError> {
        let mut active = self
            .active_steps()
            .into_iter()
            .map(|step| step.id.clone())
            .collect::<Vec<_>>();
        active.retain(|step| step != id);
        active.insert(position as usize, id.clone());
        for (position, step_id) in active.into_iter().enumerate() {
            self.step_mut(&step_id)?.position = position as u32;
        }
        Ok(())
    }

    fn renumber_active(&mut self) {
        let active = self
            .active_steps()
            .into_iter()
            .map(|step| step.id.clone())
            .collect::<Vec<_>>();
        for (position, id) in active.into_iter().enumerate() {
            if let Some(step) = self.steps.iter_mut().find(|step| step.id == id) {
                step.position = position as u32;
            }
        }
    }
}

fn clean_name(name: String) -> Result<String, WorkflowError> {
    let name = name.trim().to_owned();
    if name.is_empty() || name.len() > 128 {
        return Err(WorkflowError::InvalidName);
    }
    Ok(name)
}

fn ensure_unique_name(workflow: &Workflow, name: &str, except: Option<&WorkflowStepId>) -> Result<(), WorkflowError> {
    if workflow
        .steps
        .iter()
        .any(|step| !step.retired && Some(&step.id) != except && step.name.to_lowercase() == name.to_lowercase())
    {
        return Err(WorkflowError::DuplicateName);
    }
    Ok(())
}

fn valid_reference_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

fn valid_reference_kind(kind: &str) -> bool {
    !kind.trim().is_empty() && kind.len() <= 64 && !kind.chars().any(char::is_control)
}

impl From<&WorkflowStep> for proto::WorkflowStep {
    fn from(step: &WorkflowStep) -> Self {
        Self {
            id: step.id.to_string(),
            name: step.name.clone(),
            base_status: step.base_status.id(),
            position: step.position,
            retired: step.retired,
            replacement_id: step.replacement_id.as_ref().map(ToString::to_string),
        }
    }
}

impl TryFrom<&proto::WorkflowStep> for WorkflowStep {
    type Error = WorkflowError;

    fn try_from(step: &proto::WorkflowStep) -> Result<Self, Self::Error> {
        Ok(Self {
            id: WorkflowStepId::parse(step.id.clone())?,
            name: clean_name(step.name.clone())?,
            base_status: WorkflowBaseStatus::from_id(step.base_status).ok_or(WorkflowError::InvalidState)?,
            position: step.position,
            retired: step.retired,
            replacement_id: step
                .replacement_id
                .as_ref()
                .map(|id| WorkflowStepId::parse(id.clone()))
                .transpose()?,
        })
    }
}

impl From<&Workflow> for proto::Workflow {
    fn from(workflow: &Workflow) -> Self {
        Self {
            revision: workflow.revision,
            steps: workflow.steps.iter().map(Into::into).collect(),
            defaults: workflow
                .defaults
                .iter()
                .map(|(base_status, step_id)| proto::WorkflowDefault {
                    base_status: *base_status,
                    step_id: step_id.to_string(),
                })
                .collect(),
            references: workflow
                .references
                .values()
                .map(|reference| proto::WorkflowReference {
                    id: reference.id.clone(),
                    kind: reference.kind.clone(),
                    step_id: reference.step_id.to_string(),
                })
                .collect(),
        }
    }
}

impl TryFrom<&proto::Workflow> for Workflow {
    type Error = WorkflowError;

    fn try_from(workflow: &proto::Workflow) -> Result<Self, Self::Error> {
        if workflow.revision == 0 && workflow.steps.is_empty() {
            return Ok(Self::default());
        }
        let converted = Self {
            revision: workflow.revision,
            steps: workflow
                .steps
                .iter()
                .map(WorkflowStep::try_from)
                .collect::<Result<_, _>>()?,
            defaults: workflow
                .defaults
                .iter()
                .map(|default| Ok((default.base_status, WorkflowStepId::parse(default.step_id.clone())?)))
                .collect::<Result<_, WorkflowError>>()?,
            references: workflow
                .references
                .iter()
                .map(|reference| {
                    Ok((
                        reference.id.clone(),
                        WorkflowReference {
                            id: reference.id.clone(),
                            kind: reference.kind.clone(),
                            step_id: WorkflowStepId::parse(reference.step_id.clone())?,
                        },
                    ))
                })
                .collect::<Result<_, WorkflowError>>()?,
        };
        converted.validate()?;
        Ok(converted)
    }
}

#[cfg(test)]
mod tests;
