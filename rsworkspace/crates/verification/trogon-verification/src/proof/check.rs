use super::*;

fn same_inventory(given: &[String], expected: &[String]) -> bool {
    given.len() == expected.len() && unique(given) && given.iter().all(|i| expected.contains(i))
}

impl Proofs {
    // A dispatcher may stop after authorization but before requesting a check.
    fn expired_dispatch(&self, ctx: &Context<'_>, revision: u64) -> Result<&ProofCheckGrant, String> {
        let grant = self.requests.get(ctx.key).ok_or("unknown check")?;
        let a = grant.authorization.as_ref().ok_or("missing check authority")?;
        let task = self.tasks.get(&grant.task).ok_or("unknown task")?;
        require(
            ctx.role == "coordinator"
                && a.check == ctx.key
                && ctx.now >= a.deadline
                && task.revision == revision
                && task.generation == grant.generation
                && task.checks.get(&a.slot) == Some(a)
                && task.submitted()? == grant.artifact,
            "unexpired or obsolete dispatch",
        )?;
        Ok(grant)
    }

    pub(super) fn decide_check(&self, ctx: &Context<'_>, revision: u64, action: &Action) -> Result<Fact, String> {
        let grant = self.requests.get(ctx.key).ok_or("unknown check")?;
        let a = grant.authorization.as_ref().ok_or("missing check authority")?;
        let t = self.tasks.get(&grant.task).ok_or("unknown task")?;
        require(t.revision == revision, "wrong revision")?;
        if let Action::ReportInterruption(i) = action {
            require(present(&i.diagnostic), "missing interruption diagnostic")?;
            if let Some(x) = self.checks.get(ctx.key) {
                require(
                    x.outcome.is_none() && (!i.timed_out || ctx.now >= a.deadline),
                    "early timeout or terminal check",
                )?;
            } else {
                require(i.timed_out, "check was not requested")?;
                self.expired_dispatch(ctx, revision)?;
            }
            return Ok(Fact::CheckInterrupted(i.clone()));
        }
        let c = self.work_live(ctx, revision, &t.claim, &t.requirement)?;
        require(
            ctx.now < a.deadline
                && trusted(ctx, &a.verifier)
                && trusted(ctx, &grant.artifact)
                && t.submitted()? == grant.artifact
                && t.generation == grant.generation
                && t.checks.get(&a.slot) == Some(a),
            "expired, stale or withdrawn check grant",
        )?;
        if let Action::RequestCheck(r) = action {
            require(
                !self.checks.contains_key(ctx.key) && r.task == grant.task,
                "duplicate or mismatched request",
            )?;
            return Ok(Fact::CheckRequested(grant.clone()));
        }
        let x = self.checks.get(ctx.key).ok_or("missing check request")?;
        require(
            x.outcome.is_none() && ctx.actor == a.verifier,
            "terminal check or wrong verifier",
        )?;
        let attest = |receipt: &str, artifact: &str, manifest: &str| {
            require(
                artifact == grant.artifact
                    && manifest == c.proposal.manifest
                    && trusted(ctx, receipt)
                    && !self.receipts.contains(receipt),
                "untrusted, duplicate or mismatched receipt",
            )
        };
        match action {
            Action::RecordSupport(s) => {
                attest(&s.receipt, &s.artifact, &s.manifest)?;
                require(
                    s.method == t.requirement.method
                        && same_inventory(&s.inventory, &t.requirement.inventory)
                        && same_inventory(&s.controls, &t.requirement.controls),
                    "scope, inventory or controls mismatch",
                )?;
                Ok(Fact::ClaimSupportVerified(s.clone()))
            }
            Action::RecordRefutation(r) => {
                attest(&r.receipt, &r.artifact, &r.manifest)?;
                require(
                    trusted(ctx, &r.witness)
                        && t.requirement.inventory.contains(&r.clause)
                        && !t.requirement.controls.contains(&r.clause),
                    "missing witness or clause outside the subject",
                )?;
                Ok(Fact::CounterexampleVerified(r.clone()))
            }
            Action::RejectSubmission(r) => {
                require(present(&r.reason), "missing submission defect")?;
                Ok(Fact::SubmissionRejected(r.clone()))
            }
            Action::RecordInconclusive(i) => {
                require(
                    trusted(ctx, &i.observation)
                        && present(&i.reason)
                        && unique(&i.missing)
                        && i.missing
                            .iter()
                            .all(|v| t.requirement.inventory.contains(v) || t.requirement.controls.contains(v)),
                    "no missing evidence in scope",
                )?;
                Ok(Fact::CheckInconclusive(i.clone()))
            }
            _ => Err("invalid check transition".into()),
        }
    }

    pub(super) fn apply_check(&mut self, ctx: &Context<'_>, revision: u64, fact: &Fact) -> Result<(), String> {
        if let Fact::CheckRequested(g) = fact {
            require(!self.checks.contains_key(ctx.key), "duplicate check")?;
            self.checks.insert(
                ctx.key.into(),
                Check {
                    revision,
                    grant: g.clone(),
                    outcome: None,
                },
            );
            return Ok(());
        }
        if let Fact::CheckInterrupted(interruption) = fact
            && !self.checks.contains_key(ctx.key)
        {
            require(
                interruption.timed_out && present(&interruption.diagnostic),
                "invalid dispatch timeout",
            )?;
            let grant = self.expired_dispatch(ctx, revision)?.clone();
            self.checks.insert(
                ctx.key.into(),
                Check {
                    revision,
                    grant,
                    outcome: Some(fact.clone()),
                },
            );
            return Ok(());
        }
        let x = self.checks.get_mut(ctx.key).ok_or("check not requested")?;
        require(
            x.revision == revision && x.outcome.is_none(),
            "wrong revision or terminal check",
        )?;
        match fact {
            Fact::ClaimSupportVerified(s) => {
                self.receipts.insert(s.receipt.clone());
            }
            Fact::CounterexampleVerified(r) => {
                self.receipts.insert(r.receipt.clone());
            }
            Fact::CheckInterrupted(_) | Fact::SubmissionRejected(_) | Fact::CheckInconclusive(_) => {}
            _ => return Err("unexpected check event".into()),
        }
        x.outcome = Some(fact.clone());
        Ok(())
    }
}
