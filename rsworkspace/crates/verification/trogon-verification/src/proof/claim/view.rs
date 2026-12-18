use super::*;
use serde::Serialize;

/// Scoped review, assignment and verification desks from one project prefix.
/// Timing fields annotate recorded state and never authorize dispatch.
#[derive(Debug, Serialize)]
pub struct ProofView<'a> {
    claims: BTreeMap<&'a str, ClaimRow<'a>>,
    tasks: BTreeMap<&'a str, TaskRow<'a>>,
    checks: BTreeMap<&'a str, CheckRow<'a>>,
}

#[derive(Debug, Serialize)]
struct ClaimRow<'a> {
    revision: u64,
    manifest: &'a str,
    status: &'static str,
    remaining: u64,
    questions: &'a BTreeMap<String, Vec<String>>,
    issues: &'a BTreeSet<String>,
    decision: Option<&'a str>,
    publication: Option<&'a str>,
    reusable: bool,
}

#[derive(Debug, Serialize)]
struct TaskRow<'a> {
    claim: &'a str,
    revision: u64,
    obligation: &'a str,
    status: &'static str,
    generation: u64,
    remaining_attempts: u64,
    expires_at: Option<u64>,
    available: bool,
}

#[derive(Debug, Serialize)]
struct CheckRow<'a> {
    task: &'a str,
    generation: u64,
    slot: &'a str,
    round: u32,
    deadline: u64,
    status: &'static str,
}

impl Claim {
    fn status(&self) -> &'static str {
        match self.closed {
            Some(Closure::Declined) => "declined",
            Some(Closure::Stopped) => "stopped",
            Some(Closure::Refuted) => "refuted",
            Some(Closure::Waived) => "waived",
            None if self.replacement_required => "revision_required",
            None if !self.issues.is_empty() => "review_required",
            None if self.accepted.is_some() => "accepted",
            None if self.admission.is_some() => "admitted",
            None => "proposed",
        }
    }
}

impl Proofs {
    /// Render a project-local projection with current withdrawal and policy checks.
    pub fn view(&self, now: u64, withdrawn: &BTreeSet<String>, policy: &str) -> ProofView<'_> {
        let mut claims = BTreeMap::new();
        let mut tasks = BTreeMap::new();
        let mut checks = BTreeMap::new();
        for (id, c) in &self.claims {
            claims.insert(
                id.as_str(),
                ClaimRow {
                    revision: c.revision,
                    manifest: &c.proposal.manifest,
                    status: c.status(),
                    remaining: c.remaining,
                    questions: &c.questions,
                    issues: &c.issues,
                    decision: c.accepted.as_ref().map(|x| x.decision.as_str()),
                    publication: c.publication.as_ref().map(|x| x.publication.as_str()),
                    reusable: self.published(id, withdrawn, policy),
                },
            );
        }
        for (id, t) in &self.tasks {
            let (status, expires_at) = match &t.phase {
                Phase::Available => ("offered", None),
                Phase::Leased(l) => ("leased", Some(l.expires_at)),
                Phase::Submitted(_) => ("submitted", None),
                Phase::Concluded(c) if c.refuted => ("refuted", None),
                Phase::Concluded(_) => ("supported", None),
                Phase::Retired => ("retired", None),
            };
            let remaining_attempts = u64::from(t.admission.attempts).saturating_sub(t.generation);
            let ctx = Context {
                actor: "reader",
                role: "reader",
                kind: "task",
                key: id,
                now,
                policy,
                withdrawn,
                command_id: "projection",
            };
            let available = matches!(t.phase, Phase::Available)
                && remaining_attempts > 0
                && self.work_live(&ctx, t.revision, &t.claim, &t.requirement).is_ok();
            tasks.insert(
                id.as_str(),
                TaskRow {
                    claim: &t.claim,
                    revision: t.revision,
                    obligation: &t.requirement.obligation,
                    status,
                    generation: t.generation,
                    remaining_attempts,
                    expires_at,
                    available,
                },
            );
        }
        for (id, grant) in &self.requests {
            let Some(a) = &grant.authorization else { continue };
            let status = match self.checks.get(id).map(|x| x.outcome.as_ref()) {
                None => "authorized",
                Some(None) => "requested",
                Some(Some(Fact::CheckInterrupted(_))) => "interrupted",
                Some(Some(Fact::SubmissionRejected(_))) => "rejected",
                Some(Some(Fact::CheckInconclusive(_))) => "inconclusive",
                Some(Some(Fact::ClaimSupportVerified(_))) => "supported",
                Some(Some(Fact::CounterexampleVerified(_))) => "refuted",
                _ => "unknown",
            };
            checks.insert(
                id.as_str(),
                CheckRow {
                    task: &grant.task,
                    generation: grant.generation,
                    slot: &a.slot,
                    round: a.round,
                    deadline: a.deadline,
                    status,
                },
            );
        }
        ProofView { claims, tasks, checks }
    }
}
