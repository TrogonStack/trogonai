use super::*;

impl Proofs {
    pub(super) fn decide_task(&self, ctx: &Context<'_>, revision: u64, action: &Action) -> Result<Fact, String> {
        if let Action::OfferTask(o) = action {
            let (rev, w) = self.grants.get(ctx.key).ok_or("missing work authorization")?;
            require(
                !self.tasks.contains_key(ctx.key) && w.claim == o.claim && revision == *rev,
                "duplicate or mismatched offer",
            )?;
            self.work_live(ctx, revision, &w.claim, w.requirement.as_ref().ok_or("no requirement")?)?;
            return Ok(Fact::TaskOffered(w.clone()));
        }
        let t = self.tasks.get(ctx.key).ok_or("unknown task")?;
        require(t.revision == revision, "wrong task revision")?;
        if let Action::ExpireLease(e) = action {
            let Phase::Leased(lease) = &t.phase else {
                return Err("no lease to expire".into());
            };
            require(
                lease.generation == e.generation && lease.expires_at == e.expires_at && ctx.now >= lease.expires_at,
                "stale or early expiry",
            )?;
            return Ok(Fact::TaskLeaseExpired(*e));
        }
        if let Action::RetireTask(r) = action {
            require(
                present(&r.reason) && !matches!(t.phase, Phase::Retired | Phase::Concluded(_)),
                "task terminal or missing reason",
            )?;
            let exhausted = matches!(t.phase, Phase::Available) && t.generation >= u64::from(t.admission.attempts);
            let impossible = t.checks.values().any(|a| {
                self.checks.get(&a.check).is_some_and(|x| match &x.outcome {
                    Some(Fact::CheckInterrupted(_)) => a.round >= t.admission.rounds,
                    Some(Fact::SubmissionRejected(_) | Fact::CheckInconclusive(_)) => {
                        t.generation >= u64::from(t.admission.attempts)
                    }
                    _ => false,
                })
            });
            require(
                exhausted || impossible || self.work_live(ctx, revision, &t.claim, &t.requirement).is_err(),
                "no retirement authority",
            )?;
            return Ok(Fact::TaskRetired(r.clone()));
        }
        let claim = self.work_live(ctx, revision, &t.claim, &t.requirement)?;
        match action {
            Action::TakeTask(a) => {
                require(
                    matches!(t.phase, Phase::Available)
                        && t.generation < u64::from(t.admission.attempts)
                        && a.duration > 0,
                    "unavailable or exhausted task",
                )?;
                let expires_at = ctx.now.checked_add(a.duration).ok_or("invalid lease duration")?;
                require(expires_at <= t.admission.deadline, "lease exceeds deadline")?;
                Ok(Fact::TaskLeased(ProofLease {
                    generation: t.generation + 1,
                    holder: ctx.actor.into(),
                    expires_at,
                }))
            }
            Action::RenewLease(r) => {
                let lease = t.live(ctx, r.generation)?;
                require(
                    lease.expires_at < r.expires_at && r.expires_at <= t.admission.deadline,
                    "renewal must extend lease within deadline",
                )?;
                Ok(Fact::TaskLeaseRenewed(*r))
            }
            Action::ReleaseTask(r) => {
                t.live(ctx, r.generation)?;
                require(present(&r.reason), "missing release reason")?;
                Ok(Fact::TaskReleased(r.clone()))
            }
            Action::SubmitWork(s) => {
                t.live(ctx, s.generation)?;
                require(
                    s.package == t.requirement.package && trusted(ctx, &s.artifact),
                    "invalid package or submission",
                )?;
                Ok(Fact::WorkSubmitted(s.clone()))
            }
            Action::AuthorizeCheck(a) => {
                let artifact = t.submitted()?;
                require(
                    trusted(ctx, artifact)
                        && t.requirement.slots.contains(&a.slot)
                        && valid_token(&a.check)
                        && !self.requests.contains_key(&a.check)
                        && !self.grants.contains_key(&a.check),
                    "invalid submission, slot or check key",
                )?;
                require(
                    a.round <= t.admission.rounds && a.deadline > ctx.now && a.deadline <= t.admission.deadline,
                    "check exceeds round or deadline limit",
                )?;
                require(
                    trusted(ctx, &a.verifier)
                        && a.verifier != claim.author
                        && !t.contributors.contains(&a.verifier)
                        && !t.checks.values().any(|x| x.verifier == a.verifier && x.slot != a.slot),
                    "verifier is not independent",
                )?;
                if let Some(prior) = t.checks.get(&a.slot) {
                    let check = self.checks.get(&prior.check).ok_or("prior check not requested")?;
                    require(
                        prior.round.checked_add(1) == Some(a.round)
                            && matches!(check.outcome, Some(Fact::CheckInterrupted(_))),
                        "prior round remains active or cannot be retried",
                    )?;
                } else {
                    require(a.round == 1, "first round must be one")?;
                }
                Ok(Fact::CheckAuthorized(ProofCheckGrant {
                    task: ctx.key.into(),
                    generation: t.generation,
                    artifact: artifact.into(),
                    authorization: Some(a.clone()),
                }))
            }
            Action::ReturnTask(r) => {
                t.submitted()?;
                require(
                    t.generation < u64::from(t.admission.attempts) && present(&r.reason),
                    "missing reason or exhausted attempts",
                )?;
                let mut defective = false;
                for a in t.checks.values() {
                    match self.checks.get(&a.check).and_then(|x| x.outcome.as_ref()) {
                        Some(Fact::SubmissionRejected(_) | Fact::CheckInconclusive(_)) => defective = true,
                        Some(Fact::ClaimSupportVerified(_) | Fact::CheckInterrupted(_)) => {}
                        _ => return Err("pending or adverse check".into()),
                    }
                }
                require(defective, "no rejected or inconclusive submission")?;
                Ok(Fact::TaskReturned(r.clone()))
            }
            Action::ConcludeTask(_) => {
                t.submitted()?;
                require(t.checks.len() == t.requirement.slots.len(), "missing independent check")?;
                let mut checks = Vec::new();
                let mut refuted = None;
                for a in t.checks.values() {
                    let x = self.checks.get(&a.check).ok_or("no check result")?;
                    let adverse = x.decisive(ctx.withdrawn)?;
                    require(refuted.is_none_or(|old| old == adverse), "contradictory check outcomes")?;
                    refuted = Some(adverse);
                    checks.push(a.check.clone());
                }
                Ok(Fact::TaskConcluded(ProofConclusion {
                    checks,
                    refuted: refuted.ok_or("empty conclusion")?,
                }))
            }
            _ => Err("invalid task transition".into()),
        }
    }

    pub(super) fn apply_task(&mut self, ctx: &Context<'_>, revision: u64, fact: &Fact) -> Result<(), String> {
        if let Fact::TaskOffered(w) = fact {
            require(!self.tasks.contains_key(ctx.key), "duplicate offer")?;
            let t = Task {
                revision,
                claim: w.claim.clone(),
                requirement: w.requirement.clone().ok_or("no requirement")?,
                admission: w.admission.clone().ok_or("no admission")?,
                phase: Phase::Available,
                generation: 0,
                checks: BTreeMap::new(),
                contributors: BTreeSet::new(),
            };
            self.tasks.insert(ctx.key.into(), t);
            return Ok(());
        }
        let t = self.tasks.get_mut(ctx.key).ok_or("task not offered")?;
        require(t.revision == revision, "task revision mismatch")?;
        match fact {
            Fact::TaskLeased(l) => {
                t.phase = Phase::Leased(l.clone());
                t.generation = l.generation;
                t.contributors.insert(l.holder.clone());
                self.claims
                    .get_mut(&t.claim)
                    .ok_or("missing claim")?
                    .participants
                    .insert(l.holder.clone());
            }
            Fact::TaskLeaseRenewed(r) => {
                let Phase::Leased(lease) = &mut t.phase else {
                    return Err("renewal without lease".into());
                };
                lease.expires_at = r.expires_at;
            }
            Fact::TaskReleased(_) | Fact::TaskLeaseExpired(_) | Fact::TaskReturned(_) => {
                t.phase = Phase::Available;
                t.checks.clear();
            }
            Fact::WorkSubmitted(s) => t.phase = Phase::Submitted(s.artifact.clone()),
            Fact::CheckAuthorized(g) => {
                let a = g.authorization.as_ref().ok_or("missing authorization")?;
                self.claims
                    .get_mut(&t.claim)
                    .ok_or("missing claim")?
                    .participants
                    .insert(a.verifier.clone());
                t.checks.insert(a.slot.clone(), a.clone());
                self.requests.insert(a.check.clone(), g.clone());
            }
            Fact::TaskConcluded(c) => t.phase = Phase::Concluded(c.clone()),
            Fact::TaskRetired(_) => t.phase = Phase::Retired,
            _ => return Err("unexpected task event".into()),
        }
        Ok(())
    }
}
