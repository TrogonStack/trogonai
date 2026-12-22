use super::*;

impl Proofs {
    pub(crate) fn restrict(&self, blocked: &mut BTreeSet<String>, held: impl Fn(&str) -> bool) {
        for (id, claim) in &self.claims {
            if held(id) {
                blocked.insert(claim.proposal.manifest.clone());
                if let Some(decision) = &claim.accepted {
                    blocked.insert(decision.decision.clone());
                }
            }
        }
    }

    /// Manifest of the head revision, including an unreviewed successor.
    pub fn manifest(&self, claim: &str) -> Option<&str> {
        self.claims.get(claim).map(|c| c.proposal.manifest.as_str())
    }

    /// Current approval and all its supporting decisions still carry authority.
    pub fn published(&self, claim: &str, withdrawn: &BTreeSet<String>, policy: &str) -> bool {
        let Some(c) = self.claims.get(claim) else { return false };
        let (Some(p), Some(a)) = (&c.publication, &c.accepted) else {
            return false;
        };
        p.decision == a.decision
            && !withdrawn.contains(&p.publication)
            && !withdrawn.contains(&p.approval)
            && self.verify_route(claim, a, withdrawn, policy, None).is_ok()
    }

    /// Recorded supporting receipt IDs. Call `published` separately for live use.
    pub fn evidence(&self, claim: &str) -> BTreeSet<String> {
        let Some(c) = self.claims.get(claim) else {
            return BTreeSet::new();
        };
        if let Some(a) = &c.accepted {
            return a.receipts.iter().cloned().collect();
        }
        self.direct_receipts(c, &BTreeSet::new()).unwrap_or_default()
    }

    pub(super) fn check_edges(&self, ctx: &Context<'_>, p: &ProposeDecomposition) -> Result<(), String> {
        let mut children = BTreeSet::new();
        for pin in &p.children {
            let child = self.claims.get(&pin.claim).ok_or("missing child")?;
            require(
                children.insert(pin.claim.as_str())
                    && child.revision == pin.revision
                    && child.proposal.manifest == pin.manifest
                    && trusted(ctx, &pin.binding)
                    && trusted(ctx, &pin.decision),
                "duplicate or stale child or missing binding",
            )?;
        }
        let mut visited = BTreeSet::new();
        let mut queue: Vec<_> = children.into_iter().collect();
        while let Some(id) = queue.pop() {
            require(id != ctx.key, "cyclic decomposition")?;
            if !visited.insert(id) {
                continue;
            }
            let c = self.claims.get(id).ok_or("unknown child")?;
            for r in c.routes.values().filter(|r| !r.declined) {
                queue.extend(r.proposal.children.iter().map(|p| p.claim.as_str()));
            }
        }
        Ok(())
    }

    fn direct_receipts(&self, c: &Claim, withdrawn: &BTreeSet<String>) -> Result<BTreeSet<String>, String> {
        let mut result = BTreeSet::new();
        for r in &c.proposal.requirements {
            let task = self.tasks.get(&r.task).ok_or("missing required task")?;
            let Phase::Concluded(end) = &task.phase else {
                return Err("unfinished task".into());
            };
            require(
                !end.refuted && !withdrawn.contains(&r.package) && end.checks.len() == r.slots.len(),
                "unsupported or incomplete obligation",
            )?;
            for id in &end.checks {
                let check = self.checks.get(id).ok_or("missing terminal check")?;
                require(!check.decisive(withdrawn)?, "adverse outcome")?;
                let Some(Fact::ClaimSupportVerified(s)) = &check.outcome else {
                    return Err("receipt is not supporting evidence".into());
                };
                require(result.insert(s.receipt.clone()), "duplicate supporting receipt")?;
            }
        }
        Ok(result)
    }

    fn verify_node(
        &self,
        id: &str,
        c: &Claim,
        withdrawn: &BTreeSet<String>,
        policy: &str,
        reviewer: Option<&str>,
    ) -> Result<(), String> {
        require(
            c.closed.is_none() && !c.replacement_required && c.issues.is_empty() && c.questions.is_empty(),
            "claim is closed or held",
        )?;
        require(
            c.admission.as_ref().is_some_and(|a| a.policy == policy)
                && !withdrawn.contains(policy)
                && !withdrawn.contains(&c.proposal.manifest),
            "obsolete policy or input",
        )?;
        if let Some(actor) = reviewer {
            require(!c.participants.contains(actor), "reviewer participated in proof route")?;
        }
        for r in &c.proposal.requirements {
            require(!c.held(r), "ambiguous obligation")?;
            if let Some(t) = self.tasks.get(&r.task) {
                require(
                    t.claim == id && t.revision == c.revision,
                    "task belongs to a different claim revision",
                )?;
                require(
                    t.checks.values().all(|a| {
                        self.checks
                            .get(&a.check)
                            .is_some_and(|x| !matches!(x.outcome, None | Some(Fact::CounterexampleVerified(_))))
                    }),
                    "pending or adverse direct check",
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn verify_route(
        &self,
        id: &str,
        decision: &AcceptClaim,
        withdrawn: &BTreeSet<String>,
        policy: &str,
        reviewer: Option<&str>,
    ) -> Result<(), String> {
        let mut queue = vec![(id, decision)];
        let mut seen = BTreeSet::new();
        while let Some((key, a)) = queue.pop() {
            if !seen.insert(key) {
                continue;
            }
            let c = self.claims.get(key).ok_or("unknown claim")?;
            self.verify_node(key, c, withdrawn, policy, reviewer)?;
            require(!withdrawn.contains(&a.decision), "decision withdrawn")?;
            let receipts = if a.route.is_empty() {
                self.direct_receipts(c, withdrawn)?
            } else {
                let route = c.routes.get(&a.route).ok_or("unknown proof route")?;
                let implication = route.implication.as_ref().ok_or("missing verified implication")?;
                require(
                    !route.declined
                        && !withdrawn.contains(implication)
                        && !withdrawn.contains(&route.proposal.argument),
                    "route no longer supported",
                )?;
                let mut refs = BTreeSet::from([implication.clone()]);
                for pin in &route.proposal.children {
                    let child = self.claims.get(&pin.claim).ok_or("unknown dependency")?;
                    let accepted = child.accepted.as_ref().ok_or("missing child decision")?;
                    require(
                        pin.revision == child.revision
                            && pin.manifest == child.proposal.manifest
                            && pin.decision == accepted.decision
                            && !withdrawn.contains(&pin.binding),
                        "stale child or withdrawn binding",
                    )?;
                    refs.insert(pin.binding.clone());
                    refs.insert(pin.decision.clone());
                    queue.push((&pin.claim, accepted));
                }
                refs
            };
            require(
                !receipts.is_empty()
                    && receipts.len() == a.receipts.len()
                    && a.receipts.iter().cloned().collect::<BTreeSet<_>>() == receipts,
                "decision packet differs from verified references",
            )?;
        }
        Ok(())
    }

    pub(super) fn verify_refutation(&self, ctx: &Context<'_>, c: &Claim, r: &RefuteClaim) -> Result<(), String> {
        let mut witnessed = false;
        for req in &c.proposal.requirements {
            let Some(t) = self.tasks.get(&req.task) else { continue };
            require(
                t.claim == ctx.key && t.revision == c.revision,
                "wrong task for refutation",
            )?;
            if let Phase::Concluded(result) = &t.phase {
                if !result.refuted {
                    continue;
                }
                for id in &result.checks {
                    let x = self.checks.get(id).ok_or("missing check")?;
                    require(x.decisive(ctx.withdrawn)?, "invalid witness")?;
                    if let Some(Fact::CounterexampleVerified(v)) = &x.outcome {
                        witnessed |= v.witness == r.witness && v.clause == r.clause;
                    }
                }
            }
        }
        require(witnessed, "missing independently reproduced counterexample")
    }

    pub(super) fn unmet<'a>(&self, c: &'a Claim) -> Result<BTreeSet<&'a String>, String> {
        let mut missing = BTreeSet::new();
        for r in &c.proposal.requirements {
            if let Some(t) = self.tasks.get(&r.task) {
                for a in t.checks.values() {
                    require(
                        !matches!(
                            self.checks.get(&a.check).and_then(|x| x.outcome.as_ref()),
                            None | Some(Fact::CounterexampleVerified(_))
                        ),
                        "cannot waive a pending check or counterexample",
                    )?;
                }
                if matches!(t.phase, Phase::Concluded(_)) {
                    continue;
                }
            }
            missing.insert(&r.obligation);
        }
        Ok(missing)
    }
}
