use super::*;

/// Candidate for a live processor. Each still requires a fresh guarded command.
#[derive(Clone, Debug)]
pub struct Pending {
    /// Logical history kind.
    pub kind: &'static str,
    /// Scope-local target.
    pub key: String,
    /// Required processor role.
    pub role: &'static str,
    /// Exact obligation, attempt, or grant.
    pub command: ProofCommand,
}

impl Proofs {
    /// Recover automatic work from retained events. Calling this has no effects.
    pub fn pending(&self, now: u64, withdrawn: &BTreeSet<String>, policy: &str) -> Vec<Pending> {
        let mut out = Vec::new();
        let mut propose = |key: &str, revision: u64, action: Action| {
            let (kind, role) = owner(&action);
            let ctx = Context {
                actor: role,
                role,
                kind,
                now,
                key,
                policy,
                withdrawn,
                command_id: "projection",
            };
            let command = ProofCommand {
                revision,
                action: Some(action),
            };
            if self.decide(&ctx, &command).is_ok() {
                out.push(Pending {
                    kind,
                    key: key.to_owned(),
                    role,
                    command,
                });
            }
        };
        for (key, c) in &self.claims {
            for r in &c.proposal.requirements {
                if r.ambiguous && !c.clarified.contains(&r.obligation) {
                    propose(
                        key,
                        c.revision,
                        Action::RequestPolicyDecision(RequestPolicyDecision {
                            question: r.task.clone(),
                            obligations: vec![r.obligation.clone()],
                            examples: c.proposal.manifest.clone(),
                        }),
                    );
                } else if !self.grants.contains_key(&r.task) {
                    propose(
                        key,
                        c.revision,
                        Action::AuthorizeWork(AuthorizeWork {
                            obligation: r.obligation.clone(),
                        }),
                    );
                }
            }
        }
        for (key, (revision, w)) in &self.grants {
            if !self.tasks.contains_key(key) {
                propose(key, *revision, Action::OfferTask(OfferTask { claim: w.claim.clone() }));
            }
        }
        for (key, t) in &self.tasks {
            match &t.phase {
                Phase::Leased(l) if l.expires_at <= now => propose(
                    key,
                    t.revision,
                    Action::ExpireLease(ExpireLease {
                        generation: l.generation,
                        expires_at: l.expires_at,
                    }),
                ),
                Phase::Submitted(_) => propose(key, t.revision, Action::ConcludeTask(ConcludeTask {})),
                _ => {}
            }
        }
        for (key, grant) in &self.requests {
            if let Some(t) = self.tasks.get(&grant.task) {
                if grant.authorization.as_ref().is_some_and(|a| a.deadline <= now) {
                    propose(
                        key,
                        t.revision,
                        Action::ReportInterruption(ReportInterruption {
                            timed_out: true,
                            diagnostic: "check deadline elapsed".into(),
                        }),
                    );
                } else if !self.checks.contains_key(key) {
                    propose(
                        key,
                        t.revision,
                        Action::RequestCheck(RequestCheck {
                            task: grant.task.clone(),
                        }),
                    );
                }
            }
        }
        out
    }
}
