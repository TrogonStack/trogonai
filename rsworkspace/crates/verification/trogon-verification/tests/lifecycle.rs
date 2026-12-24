#[path = "support/lifecycle.rs"]
mod support;

use prost::Message;
use std::collections::BTreeSet;
use support::{Step, lifecycle_steps};
use trogon_verification::Context;
use trogon_verification::lifecycle::{Lifecycle, event_name, owner, probe_operation, work};
use trogon_verification::wire::{lifecycle_command::Action, *};

#[derive(Clone, Default)]
struct Project {
    state: Lifecycle,
    withdrawn: BTreeSet<String>,
}

fn published(claim: &str, subject: &str) -> bool {
    matches!(
        (claim, subject),
        ("design-proof", "design-v1") | ("source-proof", "source-v1")
    )
}

fn context<'a>(step: &'a Step, withdrawn: &'a BTreeSet<String>) -> Context<'a> {
    let (kind, role) = owner(&step.2);
    Context {
        key: step.0,
        actor: step.1,
        kind,
        role,
        now: 100,
        policy: "policy-v1",
        withdrawn,
        command_id: "command",
    }
}

impl Project {
    fn decide(&self, step: &Step) -> Result<LifecycleEvent, String> {
        self.state.decide(
            &context(step, &self.withdrawn),
            &LifecycleCommand {
                action: Some(step.2.clone()),
            },
            &published,
        )
    }
    fn commit(&mut self, step: &Step) -> Result<LifecycleEvent, String> {
        let fact = self.decide(step)?;
        self.state.apply(&context(step, &self.withdrawn), &fact)?;
        Ok(fact)
    }
    fn pending(&self, operation: &str) -> bool {
        self.state.dispatchable(
            &Context {
                actor: "dispatcher",
                role: "dispatcher",
                now: 100,
                key: operation,
                kind: "delivery",
                policy: "policy-v1",
                withdrawn: &self.withdrawn,
                command_id: "begin",
            },
            operation,
            &published,
        )
    }
    fn before(name: &str) -> Result<(Self, Step), String> {
        let mut project = Self::default();
        for step in lifecycle_steps() {
            let fact = project.decide(&step)?;
            if event_name(&fact)? == name {
                return Ok((project, step));
            }
            project.commit(&step)?;
        }
        Err(format!("missing {name}"))
    }
}

fn finding(key: &'static str, target: &str, claim: &str) -> Step {
    (
        key,
        "detector",
        Action::RecordFinding(RecordFinding {
            source_key: key.into(),
            rule: "resume".into(),
            observation_ref: "observed".into(),
            assessment_ref: "credible".into(),
            target_id: target.into(),
            claim_id: claim.into(),
            credible: true,
        }),
    )
}

fn halt(generation: u64) -> Step {
    (
        "scheduler",
        "incident",
        Action::HaltDeployment(HaltDeployment {
            generation,
            reason: "route mismatch".into(),
            cause_ref: "drift".into(),
            operation: "isolate".into(),
        }),
    )
}

#[test]
fn replay_reconstructs_current_provider_work_without_reauthorizing_historical_decisions() -> Result<(), String> {
    let mut project = Project::default();
    let mut replay = Project::default();
    let mut operations = BTreeSet::new();
    for step in lifecycle_steps() {
        let event = project.commit(&step)?;
        let recovered = LifecycleEvent::decode(event.encode_to_vec().as_slice()).map_err(|e| e.to_string())?;
        assert_eq!(event, recovered);
        let mut original = context(&step, &replay.withdrawn);
        original.now = 2000;
        replay.state.apply(&original, &recovered)?;
        for job in work(&event) {
            assert!(operations.insert(job.operation.clone()));
            assert!(project.pending(&job.operation), "{}", job.operation);
        }
        for id in &operations {
            assert_eq!(project.pending(id), replay.pending(id));
        }
    }
    assert_eq!(operations.len(), 7);
    assert!(operations.iter().all(|id| !replay.pending(id)));
    Ok(())
}

#[test]
fn both_evidence_gates_bind_the_subject_and_pinned_policy() -> Result<(), String> {
    for (event, missing) in [
        ("DesignApproved", "design-proof"),
        ("CandidateConfirmed", "source-proof"),
        ("ReleaseApproved", "design-proof"),
        ("DeploymentStarted", "source-proof"),
    ] {
        let (project, step) = Project::before(event)?;
        let mut ctx = context(&step, &project.withdrawn);
        let command = LifecycleCommand {
            action: Some(step.2.clone()),
        };
        assert!(
            project
                .state
                .decide(&ctx, &command, &|claim, subject| claim != missing
                    && published(claim, subject))
                .is_err()
        );
        ctx.policy = "other-policy";
        assert!(project.state.decide(&ctx, &command, &published).is_err());
        ctx.policy = "policy-v1";
        ctx.role = "contributor";
        assert!(project.state.decide(&ctx, &command, &published).is_err());
    }
    let (mut project, step) = Project::before("ReleaseApproved")?;
    project.commit(&finding("conflict", "", "source-proof"))?;
    assert!(project.state.claim_held("source-proof"));
    assert!(project.decide(&step).is_err());
    Ok(())
}

#[test]
fn patch_and_artifact_receipts_cannot_cross_attempts_or_lose_inventory() -> Result<(), String> {
    let (project, mut step) = Project::before("PatchSubmitted")?;
    if let Action::SubmitPatch(packet) = &mut step.2 {
        packet.epoch -= 1;
    }
    assert!(project.decide(&step).is_err());
    let (project, mut step) = Project::before("SourceAccepted")?;
    step.1 = "dev";
    assert!(project.decide(&step).is_err());
    let (project, mut step) = Project::before("ArtifactChecksRecorded")?;
    if let Action::RecordArtifactChecks(packet) = &mut step.2 {
        packet.checked_items.pop();
    }
    assert!(project.decide(&step).is_err());
    let (project, mut step) = Project::before("ReleaseApproved")?;
    for actor in ["author", "dev", "builder", "checker"] {
        step.1 = actor;
        assert!(project.decide(&step).is_err());
    }
    Ok(())
}

#[test]
fn recheck_release_authority_at_dispatch_and_preserve_independent_containment() -> Result<(), String> {
    let (mut project, activation) = Project::before("ActivationObserved")?;
    assert!(project.pending("install"));
    let mut withdrawn = project.clone();
    withdrawn.withdrawn.insert("controls".into());
    assert!(!withdrawn.pending("install"));
    assert!(withdrawn.decide(&activation).is_err());
    project.commit(&finding("incident", "scheduler", ""))?;
    assert!(!project.pending("install"));
    assert!(project.decide(&activation).is_err());
    assert!(project.decide(&halt(0)).is_err());
    project.commit(&halt(1))?;
    assert!(project.pending("isolate"));
    assert!(project.decide(&activation).is_err());
    project.commit(&(
        "scheduler",
        "observer",
        Action::ConfirmContainment(ConfirmContainment {
            generation: 1,
            operation: "isolate".into(),
            settlements_ref: "settled".into(),
            fence_ref: "fence".into(),
            baseline_ref: "contained".into(),
        }),
    ))?;
    assert!(!project.pending("isolate"));
    Ok(())
}

#[test]
fn an_uncertain_install_needs_readback_and_a_failed_probe_blocks_traffic() -> Result<(), String> {
    let (mut project, mut activation) = Project::before("ActivationObserved")?;
    project.commit(&(
        "scheduler",
        "reconciler",
        Action::ReportUncertainty(ReportUncertainty {
            generation: 1,
            operation: "install".into(),
            observation_ref: "lost".into(),
            reason: "timeout".into(),
        }),
    ))?;
    assert!(!project.pending("install"));
    if let Action::RecordActivation(p) = &mut activation.2 {
        p.artifact_ref = "substitution".into();
    }
    assert!(project.decide(&activation).is_err());
    if let Action::RecordActivation(p) = &mut activation.2 {
        p.artifact_ref = "wasm".into();
    }
    project.commit(&activation)?;
    let (_, traffic) = Project::before("TrafficAuthorized")?;
    assert!(project.decide(&traffic).is_err());
    for slot in ["resume", "reject"] {
        let operation = probe_operation("install", slot);
        assert!(project.pending(&operation));
        let step = (
            "scheduler",
            "runner",
            Action::RecordProbe(RecordProbe {
                generation: 1,
                operation: operation.clone(),
                deployment_ref: "instance".into(),
                slot: slot.into(),
                passed: slot == "resume",
                evidence_ref: "sample".into(),
            }),
        );
        project.commit(&step)?;
        assert!(!project.pending(&operation));
        assert!(project.decide(&step).is_err());
    }
    assert!(project.decide(&traffic).is_err());
    Ok(())
}

#[test]
fn a_new_observation_cancels_pending_feedback_and_reopens_triage() -> Result<(), String> {
    let mut project = Project::default();
    project.commit(&finding("incident", "scheduler", ""))?;
    project.commit(&(
        "incident",
        "lead",
        Action::TriageFinding(TriageFinding {
            revision: 1,
            rationale_ref: "incident".into(),
            owner: "owner".into(),
            review_by: 200,
            regression_required: true,
            confirmed: true,
        }),
    ))?;
    project.commit(&(
        "incident",
        "data",
        Action::ApproveRegression(ApproveRegression {
            revision: 1,
            example_ref: "repro".into(),
            design_ref: "design-v1".into(),
            review_ref: "redacted".into(),
            atlas_operation: "atlas".into(),
            board_operation: "board".into(),
        }),
    ))?;
    assert!(project.pending("atlas"));
    assert!(!project.pending("board"));
    let board = (
        "incident",
        "adapter",
        Action::ConfirmFeedback(ConfirmFeedback {
            revision: 1,
            example_ref: "repro".into(),
            operation: "board".into(),
            acknowledgement_ref: "issue-version".into(),
            issue_ref: "issue".into(),
            next_operation: String::new(),
        }),
    );
    assert!(project.decide(&board).is_err());
    project.commit(&(
        "incident",
        "adapter",
        Action::ConfirmFeedback(ConfirmFeedback {
            revision: 1,
            example_ref: "repro".into(),
            operation: "atlas".into(),
            acknowledgement_ref: "case-version".into(),
            next_operation: "board".into(),
            issue_ref: String::new(),
        }),
    ))?;
    assert!(!project.pending("atlas"));
    assert!(project.pending("board"));
    let mut approved = project.clone();
    approved.commit(&board)?;
    let mut successor = (
        "fix",
        "author",
        Action::OpenChange(OpenChange {
            design_ref: "design-v2".into(),
            gate_ref: "design-and-code".into(),
            policy_ref: "policy-v1".into(),
            design_claims: vec!["design-proof".into()],
            implementation_claims: vec!["source-proof".into()],
            finding_id: "incident".into(),
            example_ref: "repro".into(),
            issue_ref: "issue".into(),
            ..Default::default()
        }),
    );
    approved.commit(&successor)?;
    successor.0 = "duplicate";
    assert!(approved.decide(&successor).is_err());
    project.commit(&(
        "incident",
        "detector",
        Action::AddFindingEvidence(AddFindingEvidence {
            source_key: "followup".into(),
            observation_ref: "new".into(),
            assessment_ref: "current".into(),
            relationship: "same-rule".into(),
            credible: true,
        }),
    ))?;
    assert!(!project.pending("board"));
    assert!(project.decide(&board).is_err());
    Ok(())
}

#[test]
fn a_remedy_approval_is_bound_to_every_current_finding_revision() -> Result<(), String> {
    let (mut project, mut approve) = Project::before("ReleaseApproved")?;
    project.commit(&finding("risk", "scheduler", ""))?;
    project.commit(&(
        "risk",
        "lead",
        Action::TriageFinding(TriageFinding {
            revision: 1,
            rationale_ref: "defect".into(),
            owner: "ops".into(),
            review_by: 300,
            regression_required: true,
            confirmed: true,
        }),
    ))?;
    project.commit(&(
        "risk",
        "lead",
        Action::AuthorizeRemediation(AuthorizeRemediation {
            revision: 1,
            grant_ref: "exception".into(),
            release_id: "release".into(),
            candidate_ref: "candidate".into(),
            artifact_ref: "wasm".into(),
            target_id: "scheduler".into(),
            baseline_generation: 0,
            expires_at: 300,
            rationale_ref: "repair".into(),
        }),
    ))?;
    assert!(project.decide(&approve).is_err());
    if let Action::ApproveRelease(packet) = &mut approve.2 {
        packet.grant_refs.push("exception".into());
    }
    project.commit(&approve)?;
    let (_, start) = Project::before("DeploymentStarted")?;
    assert!(project.decide(&start).is_ok());
    let mut second = project.clone();
    second.commit(&finding("another-risk", "scheduler", ""))?;
    assert!(second.decide(&start).is_err());
    project.commit(&(
        "risk",
        "detector",
        Action::AddFindingEvidence(AddFindingEvidence {
            source_key: "related".into(),
            observation_ref: "counterexample".into(),
            assessment_ref: "failure".into(),
            relationship: "same-rule".into(),
            credible: true,
        }),
    ))?;
    assert!(project.decide(&start).is_err());
    assert!(
        project
            .state
            .view()
            .iter()
            .any(|v| v.key == "risk" && v.held && v.phase == "needs_triage")
    );
    Ok(())
}

#[test]
fn retained_bytes_need_fresh_checks_and_a_new_target_generation() -> Result<(), String> {
    let mut project = Project::default();
    for step in lifecycle_steps() {
        project.commit(&step)?;
    }
    assert!(
        project
            .state
            .view()
            .iter()
            .any(|v| v.key == "scheduler" && v.phase == "serving" && v.generation == Some(1))
    );
    let (_, request) = Project::before("BuildRequested")?;
    let Action::RequestBuild(RequestBuild {
        plan: Some(mut plan), ..
    }) = request.2
    else {
        return Err("missing build".into());
    };
    plan.baseline_generation = 1;
    plan.baseline_ref = "instance".into();
    plan.plan_ref = "rollback".into();
    let mut restore = (
        "restore",
        "operator",
        Action::RequestRollback(RequestRollback {
            plan: Some(plan),
            prior_release_id: "release".into(),
            artifact_ref: "other".into(),
            provenance_ref: "provenance".into(),
            cause_ref: "failure".into(),
        }),
    );
    assert!(project.decide(&restore).is_err());
    if let Action::RequestRollback(p) = &mut restore.2 {
        p.artifact_ref = "wasm".into();
    }
    project.commit(&restore)?;
    let (_, mut approve) = Project::before("ReleaseApproved")?;
    approve.0 = "restore";
    if let Action::ApproveRelease(p) = &mut approve.2 {
        p.approval_ref = "restore-approved".into();
        p.plan_ref = "rollback".into();
    }
    assert!(project.decide(&approve).is_err());
    let (_, mut checks) = Project::before("ArtifactChecksRecorded")?;
    checks.0 = "restore";
    project.commit(&checks)?;
    project.commit(&approve)?;
    project.commit(&(
        "scheduler",
        "controller",
        Action::StartDeployment(StartDeployment {
            release_id: "restore".into(),
            generation: 2,
            approval_ref: "restore-approved".into(),
            plan_ref: "rollback".into(),
            artifact_ref: "wasm".into(),
            baseline_ref: "instance".into(),
        }),
    ))?;
    assert!(project.decide(&halt(1)).is_err());
    assert!(
        project
            .state
            .view()
            .iter()
            .any(|v| v.key == "scheduler" && v.phase == "started" && v.generation == Some(2))
    );
    Ok(())
}
