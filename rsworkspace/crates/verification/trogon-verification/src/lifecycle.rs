mod change;
mod deployment;
mod finding;
mod release;

use std::collections::{BTreeMap, BTreeSet};

use prost::Message;
use sha2::{Digest, Sha256};

use crate::wire::{lifecycle_command::Action, lifecycle_event::Fact, *};
use crate::{Context, Work};

use change::Change;
use deployment::Deployment;
use finding::Finding;
use release::Release;

type Published<'a> = dyn Fn(&str, &str) -> bool + 'a;

#[derive(Clone, Debug, Default)]
pub struct Lifecycle {
    changes: BTreeMap<String, Change>,
    releases: BTreeMap<String, Release>,
    deployments: BTreeMap<String, Deployment>,
    findings: BTreeMap<String, Finding>,
    operations: BTreeSet<String>,
    candidates: BTreeSet<String>,
    successors: BTreeMap<String, String>,
    used_feedback: BTreeSet<String>,
    observations: BTreeSet<String>,
    grants: BTreeSet<String>,
    deployed: BTreeSet<String>,
}

fn require(condition: bool, reason: &str) -> Result<(), String> {
    condition.then_some(()).ok_or_else(|| reason.to_owned())
}

fn present(value: &str) -> bool {
    !value.is_empty() && value.len() <= 1024 && value.trim() == value && !value.chars().any(char::is_control)
}

fn unique(items: &[String]) -> bool {
    let mut seen = BTreeSet::new();
    items.iter().all(|item| present(item) && seen.insert(item))
}

fn inventory(items: &[String]) -> bool {
    !items.is_empty() && unique(items)
}

fn current(ctx: &Context<'_>, pins: &[&str]) -> Result<(), String> {
    require(
        pins.iter().all(|pin| !ctx.withdrawn.contains(*pin)),
        "withdrawn evidence",
    )
}

macro_rules! contracts {
    ($($action:ident => $fact:ident, $kind:literal, $role:literal, [$($field:ident),*];)*) => {
        pub fn owner(action: &Action) -> (&'static str, &'static str) {
            match action {
                $(Action::$action(_) => ($kind, $role),)*
            }
        }

        fn prepare(ctx: &Context<'_>, command: &LifecycleCommand) -> Result<Fact, String> {
            let action = command.action.as_ref().ok_or("missing lifecycle action")?;
            require(owner(action) == (ctx.kind, ctx.role), "wrong lifecycle owner or role")?;
            match action {
                $(Action::$action(packet) => {
                    $(require(present(&packet.$field), concat!("invalid ", stringify!($field)))?;)*
                    Ok(Fact::$fact(packet.clone()))
                })*
            }
        }

        pub fn event_name(event: &LifecycleEvent) -> Result<&'static str, String> {
            match event.fact.as_ref().ok_or("missing lifecycle fact")? {
                $(Fact::$fact(_) => Ok(stringify!($fact)),)*
            }
        }
    };
}

contracts! {
    OpenChange => ChangeOpened, "change", "product-owner", [design_ref, gate_ref, policy_ref];
    ApproveDesign => DesignApproved, "change", "design-reviewer", [design_ref, approval_ref];
    DeclineDesign => DesignDeclined, "change", "design-reviewer", [design_ref, clause, reason_ref];
    RequestImplementation => ImplementationRequested, "change", "engineering-owner", [request_key, base_ref, contract_ref, destination];
    LinkIssue => IssueLinked, "change", "board-adapter", [request_key, issue_ref, link_ref];
    StartPatchAttempt => PatchAttemptStarted, "change", "board-adapter", [issue_ref, board_task_id, principal_id, claim_ref, base_ref, profile_ref, launch_key];
    SubmitPatch => PatchSubmitted, "change", "board-adapter", [board_task_id, principal_id, launch_key, completion_ref, patch_ref, run_ref, controls_ref, source_ref];
    EndPatchAttempt => PatchAttemptEnded, "change", "board-adapter", [launch_key, terminal_ref, reason, cleanup_ref];
    ReturnPatch => PatchReturned, "change", "code-reviewer", [patch_ref, review_ref, reason];
    AcceptSource => SourceAccepted, "change", "code-reviewer", [patch_ref, source_ref, review_ref, replay_ref];
    ConfirmCandidate => CandidateConfirmed, "change", "gate-processor", [candidate_ref, design_ref, source_ref, packet_ref];
    InvalidateCandidate => CandidateInvalidated, "change", "impact-processor", [candidate_ref, cause_ref, reason];
    SupersedeChange => ChangeSuperseded, "change", "product-owner", [successor_id, reason];
    StopChange => ChangeStopped, "change", "product-owner", [reason];
    RequestBuild => BuildRequested, "release", "release-operator", [build_key];
    RecordBuild => BuildRecorded, "release", "builder", [build_key, source_ref, artifact_ref, provenance_ref];
    FailBuild => BuildFailed, "release", "builder", [build_key, diagnostic_ref];
    RequestRollback => RollbackRequested, "release", "release-operator", [prior_release_id, artifact_ref, provenance_ref, cause_ref];
    RecordArtifactChecks => ArtifactChecksRecorded, "release", "artifact-checker", [artifact_ref, results_ref, compatibility_ref, checker_ref];
    ApproveRelease => ReleaseApproved, "release", "release-owner", [candidate_ref, plan_ref, artifact_ref, packet_ref, approval_ref];
    DeclineRelease => ReleaseDeclined, "release", "release-owner", [reason];
    WithdrawRelease => ReleaseWithdrawn, "release", "release-owner", [approval_ref, reason];
    StartDeployment => DeploymentStarted, "deployment", "rollout-controller", [release_id, approval_ref, plan_ref, artifact_ref, baseline_ref];
    AuthorizeApply => ApplyAuthorized, "deployment", "rollout-controller", [authority_ref, operation];
    RecordActivation => ActivationObserved, "deployment", "runtime-observer", [operation, artifact_ref, deployment_ref, isolation_ref];
    RecordProbe => ProbeRecorded, "deployment", "probe-runner", [deployment_ref, slot, operation, evidence_ref];
    AuthorizeTraffic => TrafficAuthorized, "deployment", "rollout-controller", [deployment_ref, authority_ref, operation];
    CompleteDeployment => DeploymentCompleted, "deployment", "runtime-observer", [deployment_ref, operation, routing_ref, health_ref];
    ReportUncertainty => DeploymentOutcomeUnknown, "deployment", "reconciler", [operation, observation_ref, reason];
    RecordDrift => DeploymentDriftDetected, "deployment", "runtime-observer", [expected_ref, observed_ref];
    HaltDeployment => DeploymentHalted, "deployment", "incident-authority", [reason, cause_ref, operation];
    ConfirmContainment => ContainmentConfirmed, "deployment", "runtime-observer", [operation, settlements_ref, fence_ref, baseline_ref];
    RecordFinding => FindingRecorded, "finding", "observation-adapter", [source_key, rule, observation_ref, assessment_ref];
    AddFindingEvidence => FindingEvidenceAdded, "finding", "observation-adapter", [source_key, observation_ref, assessment_ref, relationship];
    TriageFinding => FindingTriaged, "finding", "incident-lead", [rationale_ref, owner];
    AuthorizeRemediation => RemediationAuthorized, "finding", "incident-lead", [grant_ref, release_id, candidate_ref, artifact_ref, target_id, rationale_ref];
    RevokeRemediation => RemediationRevoked, "finding", "incident-lead", [grant_ref, reason];
    ApproveRegression => RegressionApproved, "finding", "data-reviewer", [example_ref, design_ref, review_ref, atlas_operation, board_operation];
    ConfirmFeedback => FeedbackConfirmed, "finding", "feedback-adapter", [example_ref, operation, acknowledgement_ref];
    ResolveFinding => FindingResolved, "finding", "independent-incident-reviewer", [resolution_ref];
}

fn external(fact: &Fact) -> Option<(&str, &'static str)> {
    match fact {
        Fact::ImplementationRequested(p) => Some((&p.request_key, "board")),
        Fact::PatchAttemptStarted(p) => Some((&p.launch_key, "harness")),
        Fact::BuildRequested(p) => Some((&p.build_key, "builder")),
        Fact::ApplyAuthorized(p) => Some((&p.operation, "runtime")),
        Fact::TrafficAuthorized(p) => Some((&p.operation, "runtime")),
        Fact::DeploymentHalted(p) => Some((&p.operation, "runtime")),
        Fact::RegressionApproved(p) => Some((&p.atlas_operation, "atlas")),
        Fact::FeedbackConfirmed(p) if !p.next_operation.is_empty() => Some((&p.next_operation, "board")),
        _ => None,
    }
}

pub fn probe_operation(activation_operation: &str, slot: &str) -> String {
    let mut key = Sha256::new();
    key.update(b"verification.probe.v1\0");
    key.update(activation_operation.as_bytes());
    key.update([0]);
    key.update(slot.as_bytes());
    hex::encode(key.finalize())
}

fn external_keys(fact: &Fact) -> Vec<(String, &'static str)> {
    if let Fact::ActivationObserved(activation) = fact {
        return activation
            .probe_slots
            .iter()
            .map(|slot| (probe_operation(&activation.operation, slot), "probe"))
            .collect();
    }
    external(fact)
        .map(|(id, destination)| (id.to_owned(), destination))
        .into_iter()
        .collect()
}

pub fn work(event: &LifecycleEvent) -> Vec<Work> {
    let Some(fact) = event.fact.as_ref() else {
        return Vec::new();
    };
    let payload = hex::encode(event.encode_to_vec());
    external_keys(fact)
        .into_iter()
        .map(|(operation, destination)| Work {
            operation,
            destination: destination.to_owned(),
            payload: payload.clone(),
        })
        .collect()
}

impl Lifecycle {
    pub fn decide(
        &self,
        ctx: &Context<'_>,
        command: &LifecycleCommand,
        published: &Published<'_>,
    ) -> Result<LifecycleEvent, String> {
        require(
            present(ctx.actor) && crate::valid_token(ctx.key),
            "invalid lifecycle actor or key",
        )?;
        let fact = prepare(ctx, command)?;
        for (id, _) in external_keys(&fact) {
            require(
                crate::valid_token(&id) && !self.operations.contains(&id),
                "invalid or reused operation",
            )?;
        }
        match ctx.kind {
            "change" => self.check_change(ctx, &fact, published)?,
            "release" => self.check_release(ctx, &fact, published)?,
            "deployment" => self.check_deployment(ctx, &fact, published)?,
            "finding" => self.check_finding(ctx, &fact)?,
            _ => return Err("unknown lifecycle stream".into()),
        }
        Ok(LifecycleEvent { fact: Some(fact) })
    }

    pub fn apply(&mut self, ctx: &Context<'_>, event: &LifecycleEvent) -> Result<(), String> {
        let fact = event.fact.as_ref().ok_or("missing lifecycle fact")?;
        let operations = external_keys(fact);
        for (id, _) in &operations {
            require(!self.operations.contains(id), "duplicate operation during replay")?;
        }
        match ctx.kind {
            "change" => self.fold_change(ctx, fact)?,
            "release" => self.fold_release(ctx, fact)?,
            "deployment" => self.fold_deployment(ctx, fact)?,
            "finding" => self.fold_finding(ctx, fact)?,
            _ => return Err("unknown lifecycle stream".into()),
        }
        self.operations.extend(operations.into_iter().map(|(id, _)| id));
        Ok(())
    }

    pub fn dispatchable(&self, ctx: &Context<'_>, operation: &str, published: &Published<'_>) -> bool {
        self.operations.contains(operation)
            && (self.change_pending(ctx, operation, published)
                || self.build_pending(ctx, operation, published)
                || self.rollout_pending(ctx, operation, published)
                || self.feedback_pending(ctx, operation))
    }

    fn check_feedback(&self, ctx: &Context<'_>, packet: &OpenChange) -> Result<(), String> {
        if packet.finding_id.is_empty() {
            require(
                packet.example_ref.is_empty() && packet.issue_ref.is_empty(),
                "feedback missing finding",
            )?;
        } else {
            let finding = self.findings.get(&packet.finding_id).ok_or("missing finding")?;
            require(
                finding.acknowledged(ctx, &packet.example_ref, &packet.issue_ref)
                    && !self.used_feedback.contains(&packet.example_ref),
                "feedback not available",
            )?;
        }
        Ok(())
    }

    fn baseline(&self, plan: &ReleasePlan) -> Result<(), String> {
        let matches = match self.deployments.get(&plan.target_id) {
            Some(prior) => {
                prior.generation_number() == plan.baseline_generation && prior.baseline() == Some(&plan.baseline_ref)
            }
            None => plan.baseline_generation == 0,
        };
        require(matches, "unsettled or stale target baseline")
    }

    fn check_approval(
        &self,
        ctx: &Context<'_>,
        id: &str,
        release: &Release,
        approval: &ApproveRelease,
        reviewer: &str,
        published: &Published<'_>,
    ) -> Result<(), String> {
        let change = self.qualified_change(ctx, &release.plan, published)?;
        current(ctx, &[&release.plan.baseline_ref])?;
        release.approve(ctx, approval, reviewer, change)?;
        self.check_grants(ctx, id, release, approval, reviewer)
    }

    pub fn claim_held(&self, claim: &str) -> bool {
        self.findings.values().any(|finding| finding.holds_claim(claim))
    }
}

/// Last recorded phases. Dispatch still requires the current project permissions.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct LifecycleView<'a> {
    pub kind: &'static str,
    pub key: &'a str,
    pub phase: &'static str,
    pub generation: Option<u64>,
    pub held: bool,
}

impl Lifecycle {
    fn change_held(&self, change: &Change) -> bool {
        change
            .design
            .design_claims
            .iter()
            .chain(&change.design.implementation_claims)
            .any(|claim| self.claim_held(claim))
    }

    fn target_held(&self, target: &str) -> bool {
        self.findings.values().any(|finding| finding.target_held(target))
    }

    pub fn view(&self) -> Vec<LifecycleView<'_>> {
        let mut rows = Vec::new();
        for (key, change) in &self.changes {
            rows.push(LifecycleView {
                kind: "change",
                key,
                phase: change.phase(),
                generation: None,
                held: self.change_held(change),
            });
        }
        for (key, release) in &self.releases {
            let held = self.target_held(&release.plan.target_id)
                || self
                    .changes
                    .get(&release.plan.change_id)
                    .is_some_and(|change| self.change_held(change));
            rows.push(LifecycleView {
                kind: "release",
                key,
                phase: release.phase(),
                generation: None,
                held,
            });
        }
        for (key, deployment) in &self.deployments {
            rows.push(LifecycleView {
                kind: "deployment",
                key,
                phase: deployment.phase(),
                generation: Some(deployment.generation_number()),
                held: self.target_held(key),
            });
        }
        for (key, finding) in &self.findings {
            rows.push(LifecycleView {
                kind: "finding",
                key,
                phase: finding.phase(),
                generation: None,
                held: finding.held,
            });
        }
        rows
    }
}
