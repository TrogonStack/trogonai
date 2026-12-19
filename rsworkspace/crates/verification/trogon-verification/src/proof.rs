//! Admitted proof obligations, bounded contributor attempts and independent verification.
mod check;
mod claim;
mod pending;
mod state;
mod task;

use std::collections::{BTreeMap, BTreeSet};

use crate::wire::{proof_command::Action, proof_event::Fact};
use crate::{Context, Work, valid_token, wire::*};
use claim::Claim;
pub use claim::ProofView;
pub use pending::Pending;
use state::{Check, Phase, Task};

/// Project-local projection reconstructed from the ordered proof events.
#[derive(Default, Clone, Debug)]
pub struct Proofs {
    claims: BTreeMap<String, Claim>,
    grants: BTreeMap<String, (u64, ProofWork)>,
    tasks: BTreeMap<String, Task>,
    checks: BTreeMap<String, Check>,
    requests: BTreeMap<String, ProofCheckGrant>,
    receipts: BTreeSet<String>,
    decisions: BTreeSet<String>,
    publications: BTreeSet<String>,
}

fn require(condition: bool, reason: &str) -> Result<(), String> {
    if condition { Ok(()) } else { Err(reason.to_owned()) }
}

fn present(value: &str) -> bool {
    !value.is_empty() && value == value.trim() && value.len() <= 4096 && !value.contains(char::is_control)
}

fn unique(items: &[String]) -> bool {
    !items.is_empty() && items.iter().all(|s| present(s)) && items.iter().collect::<BTreeSet<_>>().len() == items.len()
}

fn trusted(ctx: &Context<'_>, value: &str) -> bool {
    present(value) && !ctx.withdrawn.contains(value)
}

pub(crate) fn owner(action: &Action) -> (&'static str, &'static str) {
    match action {
        Action::ProposeClaim(_) | Action::ReviseClaim(_) | Action::ProposeDecomposition(_) => ("claim", "author"),
        Action::AdmitClaim(_)
        | Action::DeclineClaim(_)
        | Action::StopClaim(_)
        | Action::AdoptDecomposition(_)
        | Action::DeclineDecomposition(_)
        | Action::ResolveReview(_)
        | Action::AcceptClaim(_)
        | Action::RefuteClaim(_)
        | Action::WaiveClaim(_)
        | Action::PublishGuarantee(_)
        | Action::WithdrawGuarantee(_) => ("claim", "reviewer"),
        Action::RequestPolicyDecision(_) | Action::AuthorizeWork(_) => ("claim", "resolver"),
        Action::RecordPolicyDecision(_) => ("claim", "domain-expert"),
        Action::RequireReview(_) => ("claim", "impact-processor"),
        Action::OfferTask(_) => ("task", "dispatcher"),
        Action::TakeTask(_) | Action::RenewLease(_) | Action::ReleaseTask(_) | Action::SubmitWork(_) => {
            ("task", "contributor")
        }
        Action::ExpireLease(_)
        | Action::AuthorizeCheck(_)
        | Action::ReturnTask(_)
        | Action::ConcludeTask(_)
        | Action::RetireTask(_) => ("task", "coordinator"),
        Action::RequestCheck(_) => ("check", "dispatcher"),
        Action::ReportInterruption(_) => ("check", "coordinator"),
        Action::RecordSupport(_)
        | Action::RecordRefutation(_)
        | Action::RejectSubmission(_)
        | Action::RecordInconclusive(_) => ("check", "verifier"),
    }
}

impl Proofs {
    /// Check caller authority and decide against one verified project prefix.
    pub fn decide(&self, ctx: &Context<'_>, cmd: &ProofCommand) -> Result<ProofEvent, String> {
        let action = cmd.action.as_ref().ok_or("missing proof command")?;
        let (kind, role) = owner(action);
        require(
            ctx.kind == kind && ctx.role == role && valid_token(ctx.key) && present(ctx.actor),
            "invalid proof target or role",
        )?;
        require(cmd.revision > 0, "missing revision")?;
        let fact = match kind {
            "claim" => self.decide_claim(ctx, cmd.revision, action)?,
            "task" => self.decide_task(ctx, cmd.revision, action)?,
            "check" => self.decide_check(ctx, cmd.revision, action)?,
            _ => return Err("unknown proof target".into()),
        };
        let revision = if matches!(fact, Fact::ClaimRevised(_)) {
            cmd.revision.checked_add(1).ok_or("revision exhausted")?
        } else {
            cmd.revision
        };
        Ok(ProofEvent {
            revision,
            fact: Some(fact),
        })
    }

    /// Fold committed facts without consulting the clock or current trust policy.
    pub fn apply(&mut self, ctx: &Context<'_>, event: &ProofEvent) -> Result<(), String> {
        let fact = event.fact.as_ref().ok_or("missing proof event")?;
        match ctx.kind {
            "claim" => self.apply_claim(ctx, event.revision, fact),
            "task" => self.apply_task(ctx, event.revision, fact),
            "check" => self.apply_check(ctx, event.revision, fact),
            _ => Err("invalid proof event target".into()),
        }
    }
}

/// Stable contract name used by the journal's event projection.
pub fn event_name(event: &ProofEvent) -> Result<&'static str, String> {
    Ok(match event.fact.as_ref().ok_or("missing proof event")? {
        Fact::ClaimProposed(_) => "ClaimProposed",
        Fact::ClaimAdmitted(_) => "ClaimAdmitted",
        Fact::ClaimDeclined(_) => "ClaimDeclined",
        Fact::ClaimStopped(_) => "ClaimStopped",
        Fact::ClaimRevised(_) => "ClaimRevised",
        Fact::PolicyQuestionRaised(_) => "PolicyQuestionRaised",
        Fact::PolicyQuestionAnswered(_) => "PolicyQuestionAnswered",
        Fact::DecompositionProposed(_) => "DecompositionProposed",
        Fact::DecompositionAdopted(_) => "DecompositionAdopted",
        Fact::DecompositionDeclined(_) => "DecompositionDeclined",
        Fact::WorkAuthorized(_) => "WorkAuthorized",
        Fact::ClaimReviewRequired(_) => "ClaimReviewRequired",
        Fact::ClaimReviewResolved(_) => "ClaimReviewResolved",
        Fact::ClaimAccepted(_) => "ClaimAccepted",
        Fact::ClaimRefuted(_) => "ClaimRefuted",
        Fact::ClaimWaived(_) => "ClaimWaived",
        Fact::GuaranteePublished(_) => "GuaranteePublished",
        Fact::GuaranteeWithdrawn(_) => "GuaranteeWithdrawn",
        Fact::TaskOffered(_) => "TaskOffered",
        Fact::TaskLeased(_) => "TaskLeased",
        Fact::TaskLeaseRenewed(_) => "TaskLeaseRenewed",
        Fact::TaskReleased(_) => "TaskReleased",
        Fact::TaskLeaseExpired(_) => "TaskLeaseExpired",
        Fact::WorkSubmitted(_) => "WorkSubmitted",
        Fact::CheckAuthorized(_) => "CheckAuthorized",
        Fact::TaskReturned(_) => "TaskReturned",
        Fact::TaskConcluded(_) => "TaskConcluded",
        Fact::TaskRetired(_) => "TaskRetired",
        Fact::CheckRequested(_) => "CheckRequested",
        Fact::CheckInterrupted(_) => "CheckInterrupted",
        Fact::ClaimSupportVerified(_) => "ClaimSupportVerified",
        Fact::CounterexampleVerified(_) => "CounterexampleVerified",
        Fact::SubmissionRejected(_) => "SubmissionRejected",
        Fact::CheckInconclusive(_) => "CheckInconclusive",
    })
}

/// Internal follow-up commands that can be rebuilt after a missed notification.
pub fn work(event: &ProofEvent) -> Vec<Work> {
    match &event.fact {
        Some(Fact::WorkAuthorized(w)) => w
            .requirement
            .iter()
            .map(|r| Work {
                operation: r.task.clone(),
                destination: "offer-task".into(),
                payload: w.claim.clone(),
            })
            .collect(),
        Some(Fact::CheckAuthorized(g)) => g
            .authorization
            .iter()
            .map(|a| Work {
                operation: a.check.clone(),
                destination: "request-check".into(),
                payload: g.task.clone(),
            })
            .collect(),
        _ => vec![],
    }
}
