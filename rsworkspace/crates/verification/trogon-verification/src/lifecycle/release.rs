use super::*;

#[derive(Clone, Debug)]
pub(super) struct Release {
    pub plan: ReleasePlan,
    pending: Option<String>,
    pub build: Option<RecordBuild>,
    checks: Option<(RecordArtifactChecks, String)>,
    pub approval: Option<(ApproveRelease, String)>,
    pub closed: bool,
}

impl Release {
    fn new(plan: Option<&ReleasePlan>, pending: Option<String>, build: Option<RecordBuild>) -> Result<Self, String> {
        Ok(Self {
            plan: plan.ok_or("missing release plan")?.clone(),
            pending,
            build,
            checks: None,
            approval: None,
            closed: false,
        })
    }

    fn builder(&self, ctx: &Context<'_>, key: &str) -> Result<(), String> {
        require(
            self.plan.builder_id == ctx.actor && self.pending.as_deref() == Some(key),
            "unexpected builder or build key",
        )
    }

    fn check_artifact(&self, ctx: &Context<'_>, p: &RecordArtifactChecks) -> Result<(), String> {
        let build = self.build.as_ref().ok_or("build missing")?;
        require(
            ctx.actor != self.plan.builder_id && self.checks.is_none(),
            "artifact review not independent or repeated",
        )?;
        require(build.artifact_ref == p.artifact_ref, "artifact differs from build")?;
        require(
            unique(&p.checked_items)
                && p.checked_items.iter().all(|item| self.plan.check_items.contains(item))
                && (!p.passed || self.plan.check_items.len() == p.checked_items.len()),
            "artifact inventory mismatch",
        )?;
        current(
            ctx,
            &[
                &build.artifact_ref,
                &build.provenance_ref,
                &p.results_ref,
                &p.checker_ref,
                &p.compatibility_ref,
            ],
        )
    }

    pub(super) fn approve(
        &self,
        ctx: &Context<'_>,
        p: &ApproveRelease,
        reviewer: &str,
        change: &Change,
    ) -> Result<(), String> {
        let build = self.build.as_ref().ok_or("missing artifact")?;
        let (checks, checker) = self.checks.as_ref().ok_or("missing artifact checks")?;
        let contributor = &change.patch.as_ref().ok_or("missing patch")?.principal_id;
        require(
            [change.author.as_str(), contributor, &self.plan.builder_id, checker]
                .iter()
                .all(|id| *id != reviewer),
            "release reviewer not independent",
        )?;
        require(
            checks.passed && !self.closed && p.expires_at > ctx.now && p.expires_at <= self.plan.deadline,
            "failed checks or expired authority",
        )?;
        require(
            p.plan_ref == self.plan.plan_ref
                && p.candidate_ref == self.plan.candidate_ref
                && p.artifact_ref == build.artifact_ref,
            "approval packet mismatch",
        )?;
        current(
            ctx,
            &[
                &p.approval_ref,
                &p.plan_ref,
                &p.packet_ref,
                &build.artifact_ref,
                &build.provenance_ref,
                &checks.results_ref,
                &checks.compatibility_ref,
                &checks.checker_ref,
            ],
        )
    }
}

impl Lifecycle {
    fn check_plan(&self, ctx: &Context<'_>, plan: &ReleasePlan, published: &Published<'_>) -> Result<(), String> {
        require(
            crate::valid_token(&plan.target_id)
                && present(&plan.plan_ref)
                && present(&plan.builder_id)
                && present(&plan.baseline_ref)
                && inventory(&plan.check_items)
                && inventory(&plan.probe_slots)
                && plan.probe_slots.len() <= 32
                && plan.probe_slots.iter().all(|slot| crate::valid_token(slot))
                && plan.deadline > ctx.now,
            "invalid or expired release plan",
        )?;
        current(ctx, &[&plan.plan_ref, &plan.baseline_ref])?;
        self.qualified_change(ctx, plan, published)?;
        Ok(())
    }

    fn check_rollback(&self, ctx: &Context<'_>, p: &RequestRollback, published: &Published<'_>) -> Result<(), String> {
        let plan = p.plan.as_ref().ok_or("missing recovery plan")?;
        self.check_plan(ctx, plan, published)?;
        let prior = self
            .releases
            .get(&p.prior_release_id)
            .ok_or("unknown rollback release")?;
        let build = prior.build.as_ref().ok_or("prior build missing")?;
        require(
            self.deployed.contains(&p.prior_release_id)
                && prior.plan.target_id == plan.target_id
                && prior.plan.builder_id == plan.builder_id
                && build.source_ref == plan.source_ref
                && build.artifact_ref == p.artifact_ref
                && build.provenance_ref == p.provenance_ref,
            "rollback differs from retained deployment",
        )?;
        current(ctx, &[&p.artifact_ref, &p.provenance_ref, &p.cause_ref])
    }

    pub(super) fn check_release(
        &self,
        ctx: &Context<'_>,
        fact: &Fact,
        published: &Published<'_>,
    ) -> Result<(), String> {
        let Some(release) = self.releases.get(ctx.key) else {
            return match fact {
                Fact::BuildRequested(p) => self.check_plan(ctx, p.plan.as_ref().ok_or("missing plan")?, published),
                Fact::RollbackRequested(p) => self.check_rollback(ctx, p, published),
                _ => Err("unknown release".into()),
            };
        };
        require(!release.closed, "release already ended")?;
        if let Fact::ReleaseWithdrawn(p) = fact {
            return require(
                release
                    .approval
                    .as_ref()
                    .is_some_and(|(a, _)| a.approval_ref == p.approval_ref),
                "withdrawal does not name active approval",
            );
        }
        require(release.approval.is_none(), "release already approved")?;
        match fact {
            Fact::ReleaseDeclined(_) => return Ok(()),
            Fact::BuildFailed(p) => return release.builder(ctx, &p.build_key),
            _ => {}
        }
        self.check_plan(ctx, &release.plan, published)?;
        match fact {
            Fact::BuildRecorded(p) => {
                release.builder(ctx, &p.build_key)?;
                require(release.plan.source_ref == p.source_ref, "build from unverified source")?;
                current(ctx, &[&p.artifact_ref, &p.provenance_ref])
            }
            Fact::ArtifactChecksRecorded(p) => release.check_artifact(ctx, p),
            Fact::ReleaseApproved(p) => {
                self.baseline(&release.plan)?;
                self.check_approval(ctx, ctx.key, release, p, ctx.actor, published)
            }
            _ => Err("unexpected release fact".into()),
        }
    }

    pub(super) fn fold_release(&mut self, ctx: &Context<'_>, fact: &Fact) -> Result<(), String> {
        if !self.releases.contains_key(ctx.key) {
            let release = match fact {
                Fact::BuildRequested(p) => Release::new(p.plan.as_ref(), Some(p.build_key.clone()), None)?,
                Fact::RollbackRequested(p) => {
                    let build = self
                        .releases
                        .get(&p.prior_release_id)
                        .and_then(|r| r.build.clone())
                        .ok_or("missing retained artifact")?;
                    Release::new(p.plan.as_ref(), None, Some(build))?
                }
                _ => return Err("missing release".into()),
            };
            self.releases.insert(ctx.key.to_owned(), release);
            return Ok(());
        }
        let release = self.releases.get_mut(ctx.key).ok_or("missing release")?;
        match fact {
            Fact::BuildRecorded(p) => {
                release.pending = None;
                release.build = Some(p.clone());
            }
            Fact::ArtifactChecksRecorded(p) => release.checks = Some((p.clone(), ctx.actor.to_owned())),
            Fact::ReleaseApproved(p) => release.approval = Some((p.clone(), ctx.actor.to_owned())),
            Fact::BuildFailed(_) | Fact::ReleaseDeclined(_) | Fact::ReleaseWithdrawn(_) => release.closed = true,
            _ => return Err("unexpected release fact".into()),
        }
        Ok(())
    }

    pub(super) fn build_pending(&self, ctx: &Context<'_>, operation: &str, published: &Published<'_>) -> bool {
        self.releases.values().any(|release| {
            !release.closed
                && release.pending.as_deref() == Some(operation)
                && self.check_plan(ctx, &release.plan, published).is_ok()
        })
    }
}

impl Release {
    pub(super) fn phase(&self) -> &'static str {
        if self.closed {
            "closed"
        } else if self.approval.is_some() {
            "approved"
        } else if let Some((checks, _)) = &self.checks {
            if checks.passed {
                "checks_passed"
            } else {
                "checks_failed"
            }
        } else if self.build.is_some() {
            "built"
        } else {
            "build_requested"
        }
    }
}
