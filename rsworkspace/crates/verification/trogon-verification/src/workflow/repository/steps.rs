use super::{digest, report::Check};
use crate::wire::{command::Action, proof_command::Action as Proof, *};

const SLOT: &str = "independent-inspection";
pub(super) const VERIFIER: &str = "workflow-verifier";

pub(super) struct Step {
    pub stage: &'static str,
    pub key: String,
    pub action: Action,
    pub pins: Vec<ObjectPin>,
}

impl Step {
    pub fn register(project: &str, commit: &str, policy: &str, report: &ObjectPin) -> Self {
        Self {
            stage: "register",
            key: "scope".into(),
            action: Action::RegisterProject(RegisterProject {
                name: project.into(),
                source_scope: commit.into(),
                policy: policy.into(),
            }),
            pins: vec![report.clone()],
        }
    }

    fn proof(stage: &'static str, key: &str, action: Proof) -> Self {
        Self {
            stage,
            key: key.into(),
            action: Action::Proof(ProofCommand {
                revision: 1,
                action: Some(action),
            }),
            pins: vec![],
        }
    }

    fn pin(mut self, pin: &ObjectPin) -> Self {
        self.pins.push(pin.clone());
        self
    }
}

impl Check {
    pub fn propose(&self, domain: &str, manifest: &str, evidence: &ObjectPin) -> Step {
        let claim = ProposeClaim {
            manifest: manifest.into(),
            objective: self.objective.clone(),
            domain: domain.into(),
            requirements: vec![ProofRequirement {
                obligation: self.id.clone(),
                task: format!("{}-task", self.id),
                package: self.digest.clone(),
                method: self.method.clone(),
                inventory: self.inventory.clone(),
                controls: self.controls.clone(),
                slots: vec![SLOT.into()],
                allocation: 1,
                ambiguous: false,
            }],
        };
        Step::proof("propose", &self.id, Proof::ProposeClaim(claim)).pin(evidence)
    }

    pub fn steps(&self, policy: &str, deadline: u64, report: &ObjectPin, evidence: &ObjectPin) -> Vec<Step> {
        let task = format!("{}-task", self.id);
        let check = format!("{}-check", self.id);
        let reference = |name: &str| digest(format!("{policy}/{}/{name}", self.id).as_bytes());
        let claim = |stage, action| Step::proof(stage, &self.id, action);
        let work = |stage, action| Step::proof(stage, &task, action);
        vec![
            claim(
                "admission",
                Proof::AdmitClaim(AdmitClaim {
                    manifest: report.digest.clone(),
                    policy: policy.into(),
                    allowance: 1,
                    attempts: 1,
                    rounds: 1,
                    deadline,
                    rationale: "Inspect the committed Git input, check result and negative controls".into(),
                }),
            ),
            claim(
                "authorize",
                Proof::AuthorizeWork(AuthorizeWork {
                    obligation: self.id.clone(),
                }),
            ),
            work("offer", Proof::OfferTask(OfferTask { claim: self.id.clone() })),
            work("lease", Proof::TakeTask(TakeTask { duration: 300 })),
            work(
                "submit",
                Proof::SubmitWork(SubmitWork {
                    generation: 1,
                    package: self.digest.clone(),
                    artifact: report.digest.clone(),
                }),
            )
            .pin(report)
            .pin(evidence),
            work(
                "check",
                Proof::AuthorizeCheck(AuthorizeCheck {
                    slot: SLOT.into(),
                    check: check.clone(),
                    round: 1,
                    verifier: VERIFIER.into(),
                    deadline,
                }),
            ),
            Step::proof(
                "request",
                &check,
                Proof::RequestCheck(RequestCheck { task: task.clone() }),
            ),
            Step::proof(
                "support",
                &check,
                Proof::RecordSupport(RecordSupport {
                    receipt: self.digest.clone(),
                    artifact: report.digest.clone(),
                    manifest: report.digest.clone(),
                    method: self.method.clone(),
                    inventory: self.inventory.clone(),
                    controls: self.controls.clone(),
                }),
            )
            .pin(evidence),
            work("conclude", Proof::ConcludeTask(ConcludeTask {})),
            claim(
                "acceptance",
                Proof::AcceptClaim(AcceptClaim {
                    decision: reference("acceptance"),
                    route: String::new(),
                    receipts: vec![self.digest.clone()],
                }),
            ),
            claim(
                "publication",
                Proof::PublishGuarantee(PublishGuarantee {
                    decision: reference("acceptance"),
                    publication: reference("publication"),
                    approval: reference("approval"),
                }),
            ),
        ]
    }
}
