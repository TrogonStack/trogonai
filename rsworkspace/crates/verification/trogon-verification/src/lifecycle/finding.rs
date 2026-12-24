use super::*;

#[derive(Clone, Debug)]
pub(super) struct Finding {
    initial: RecordFinding,
    reporter: String,
    revision: u64,
    pub(super) held: bool,
    triage: Option<(TriageFinding, String)>,
    grant: Option<(AuthorizeRemediation, String)>,
    regression: Option<(ApproveRegression, String, String)>,
    atlas: Option<ConfirmFeedback>,
    board: Option<ConfirmFeedback>,
    resolved: bool,
}

impl Finding {
    pub(super) fn holds_claim(&self, claim: &str) -> bool {
        self.held && (self.initial.claim_id == claim || self.unbounded())
    }

    fn unbounded(&self) -> bool {
        self.initial.claim_id.is_empty() && self.initial.target_id.is_empty()
    }

    pub(super) fn target_held(&self, target: &str) -> bool {
        self.held && (self.initial.target_id == target || self.unbounded())
    }

    fn triaged(&self, revision: u64) -> Result<&TriageFinding, String> {
        require(revision == self.revision, "old finding evidence")?;
        self.triage
            .as_ref()
            .map(|(triage, _)| triage)
            .ok_or_else(|| "triage required".into())
    }

    fn feedback(&self, ctx: &Context<'_>) -> Result<&ApproveRegression, String> {
        let (approval, _, policy) = self.regression.as_ref().ok_or("missing export approval")?;
        require(policy == ctx.policy, "superseded export policy")?;
        current(
            ctx,
            &[&approval.review_ref, &approval.example_ref, &approval.design_ref],
        )?;
        Ok(approval)
    }

    pub(super) fn acknowledged(&self, ctx: &Context<'_>, example: &str, issue: &str) -> bool {
        let (Some(atlas), Some(board)) = (&self.atlas, &self.board) else {
            return false;
        };
        self.feedback(ctx).is_ok_and(|p| p.example_ref == example)
            && board.issue_ref == issue
            && current(ctx, &[&atlas.acknowledgement_ref, &board.acknowledgement_ref]).is_ok()
    }

    fn acknowledge(&self, ctx: &Context<'_>, packet: &ConfirmFeedback) -> Result<(), String> {
        self.triaged(packet.revision)?;
        let approval = self.feedback(ctx)?;
        require(
            packet.example_ref == approval.example_ref,
            "feedback differs from approved example",
        )?;
        current(ctx, &[&packet.acknowledgement_ref])?;
        if let Some(atlas) = &self.atlas {
            current(ctx, &[&atlas.acknowledgement_ref])?;
            require(
                self.board.is_none()
                    && packet.operation == approval.board_operation
                    && present(&packet.issue_ref)
                    && packet.next_operation.is_empty(),
                "invalid Board acknowledgement",
            )
        } else {
            require(
                packet.operation == approval.atlas_operation
                    && packet.issue_ref.is_empty()
                    && packet.next_operation == approval.board_operation,
                "Atlas acknowledgement required first",
            )
        }
    }
}

impl Lifecycle {
    fn grant_remedy(&self, ctx: &Context<'_>, finding: &Finding, packet: &AuthorizeRemediation) -> Result<(), String> {
        let triage = finding.triaged(packet.revision)?;
        require(
            triage.confirmed
                && finding.initial.target_id == packet.target_id
                && finding.held
                && !self.grants.contains(&packet.grant_ref)
                && finding.grant.as_ref().is_none_or(|(old, _)| old.expires_at <= ctx.now),
            "no available exception",
        )?;
        let release = self.releases.get(&packet.release_id).ok_or("unknown remedy release")?;
        let candidate = self.changes.get(&release.plan.change_id).ok_or("unknown change")?;
        require(
            candidate.author != ctx.actor
                && candidate.patch.as_ref().is_some_and(|p| p.principal_id != ctx.actor)
                && release.plan.builder_id != ctx.actor,
            "conflicted incident lead",
        )?;
        self.baseline(&release.plan)?;
        require(
            !release.closed
                && release.approval.is_none()
                && release.plan.target_id == packet.target_id
                && release.plan.candidate_ref == packet.candidate_ref
                && release.plan.baseline_generation == packet.baseline_generation
                && release
                    .build
                    .as_ref()
                    .is_some_and(|b| b.artifact_ref == packet.artifact_ref)
                && ctx.now < packet.expires_at
                && packet.expires_at <= release.plan.deadline,
            "remedy differs from plan",
        )?;
        current(
            ctx,
            &[
                &packet.grant_ref,
                &packet.rationale_ref,
                &packet.artifact_ref,
                &packet.candidate_ref,
            ],
        )
    }

    pub(super) fn check_grants(
        &self,
        ctx: &Context<'_>,
        id: &str,
        release: &Release,
        approval: &ApproveRelease,
        reviewer: &str,
    ) -> Result<(), String> {
        require(unique(&approval.grant_refs), "duplicate remedy grant")?;
        let mut required = BTreeSet::new();
        for finding in self
            .findings
            .values()
            .filter(|f| f.target_held(&release.plan.target_id))
        {
            let (grant, lead) = finding.grant.as_ref().ok_or("target held")?;
            require(
                grant.release_id == id
                    && grant.revision == finding.revision
                    && grant.expires_at > ctx.now
                    && grant.baseline_generation == release.plan.baseline_generation
                    && grant.candidate_ref == approval.candidate_ref
                    && grant.artifact_ref == approval.artifact_ref
                    && lead != reviewer,
                "unqualified remediation",
            )?;
            current(ctx, &[&grant.grant_ref, &grant.rationale_ref])?;
            required.insert(&grant.grant_ref);
        }
        require(
            approval.grant_refs.iter().collect::<BTreeSet<_>>() == required,
            "remedy grants differ from live holds",
        )
    }

    fn resolve(&self, ctx: &Context<'_>, finding: &Finding, packet: &ResolveFinding) -> Result<(), String> {
        let triage = finding.triaged(packet.revision)?;
        require(
            inventory(&packet.receipt_refs) && packet.receipt_refs.iter().all(|r| !ctx.withdrawn.contains(r)),
            "missing resolution receipts",
        )?;
        require(
            finding.reporter != ctx.actor
                && triage.owner != ctx.actor
                && finding.triage.as_ref().is_none_or(|(_, actor)| actor != ctx.actor)
                && finding
                    .regression
                    .as_ref()
                    .is_none_or(|(_, actor, _)| actor != ctx.actor)
                && finding.grant.as_ref().is_none_or(|(_, actor)| actor != ctx.actor),
            "resolution reviewer not independent",
        )?;
        if triage.regression_required {
            let (Some(atlas), Some(board)) = (&finding.atlas, &finding.board) else {
                return Err("feedback not acknowledged".into());
            };
            finding.feedback(ctx)?;
            require(
                packet.receipt_refs.contains(&atlas.acknowledgement_ref)
                    && packet.receipt_refs.contains(&board.acknowledgement_ref),
                "missing feedback receipts",
            )?;
        }
        if triage.confirmed && !finding.initial.target_id.is_empty() {
            let target = self
                .deployments
                .get(&finding.initial.target_id)
                .ok_or("unknown target outcome")?;
            let repaired = finding
                .grant
                .as_ref()
                .is_some_and(|(grant, _)| target.serving() == Some(&grant.release_id));
            require(target.contained() || repaired, "unsettled incident")?;
        }
        current(ctx, &[&packet.resolution_ref, &triage.rationale_ref])
    }

    pub(super) fn check_finding(&self, ctx: &Context<'_>, fact: &Fact) -> Result<(), String> {
        if let Fact::FindingRecorded(p) = fact {
            return require(
                !self.findings.contains_key(ctx.key)
                    && !self.observations.contains(&p.source_key)
                    && (p.target_id.is_empty() || crate::valid_token(&p.target_id))
                    && (p.claim_id.is_empty() || crate::valid_token(&p.claim_id)),
                "invalid or repeated finding",
            );
        }
        let finding = self.findings.get(ctx.key).ok_or("unknown finding")?;
        require(!finding.resolved, "finding already resolved")?;
        match fact {
            Fact::FindingEvidenceAdded(p) => require(
                !self.observations.contains(&p.source_key) && finding.revision < u64::MAX,
                "repeated observation or exhausted revision",
            ),
            Fact::FindingTriaged(p) => {
                require(
                    finding.triage.is_none()
                        && p.revision == finding.revision
                        && p.review_by > ctx.now
                        && (!p.confirmed || p.regression_required),
                    "invalid triage or missing regression obligation",
                )?;
                current(ctx, &[&p.rationale_ref])
            }
            Fact::RemediationAuthorized(p) => self.grant_remedy(ctx, finding, p),
            Fact::RemediationRevoked(p) => require(
                finding.grant.as_ref().is_some_and(|(g, _)| g.grant_ref == p.grant_ref),
                "unknown grant",
            ),
            Fact::RegressionApproved(p) => {
                let triage = finding.triaged(p.revision)?;
                require(
                    triage.regression_required
                        && finding.regression.is_none()
                        && finding.reporter != ctx.actor
                        && p.atlas_operation != p.board_operation
                        && crate::valid_token(&p.board_operation)
                        && !self.operations.contains(&p.board_operation),
                    "invalid regression review",
                )?;
                current(ctx, &[&p.example_ref, &p.design_ref, &p.review_ref])
            }
            Fact::FeedbackConfirmed(p) => finding.acknowledge(ctx, p),
            Fact::FindingResolved(p) => self.resolve(ctx, finding, p),
            _ => Err("unexpected finding fact".into()),
        }
    }

    pub(super) fn fold_finding(&mut self, ctx: &Context<'_>, fact: &Fact) -> Result<(), String> {
        if let Fact::FindingRecorded(p) = fact {
            require(!self.findings.contains_key(ctx.key), "duplicate finding")?;
            self.observations.insert(p.source_key.clone());
            self.findings.insert(
                ctx.key.to_owned(),
                Finding {
                    initial: p.clone(),
                    reporter: ctx.actor.to_owned(),
                    held: p.credible,
                    revision: 1,
                    triage: None,
                    grant: None,
                    regression: None,
                    atlas: None,
                    board: None,
                    resolved: false,
                },
            );
            return Ok(());
        }
        let finding = self.findings.get_mut(ctx.key).ok_or("missing finding")?;
        match fact {
            Fact::FindingEvidenceAdded(p) => {
                finding.revision = finding.revision.checked_add(1).ok_or("finding revision exhausted")?;
                self.observations.insert(p.source_key.clone());
                finding.held |= p.credible;
                finding.triage = None;
                finding.grant = None;
                finding.regression = None;
                finding.atlas = None;
                finding.board = None;
            }
            Fact::FindingTriaged(p) => {
                finding.triage = Some((p.clone(), ctx.actor.to_owned()));
                finding.held |= p.confirmed;
            }
            Fact::RemediationAuthorized(p) => {
                finding.grant = Some((p.clone(), ctx.actor.to_owned()));
                self.grants.insert(p.grant_ref.clone());
            }
            Fact::RemediationRevoked(_) => finding.grant = None,
            Fact::RegressionApproved(p) => {
                finding.regression = Some((p.clone(), ctx.actor.to_owned(), ctx.policy.to_owned()))
            }
            Fact::FeedbackConfirmed(p) if p.issue_ref.is_empty() => finding.atlas = Some(p.clone()),
            Fact::FeedbackConfirmed(p) => finding.board = Some(p.clone()),
            Fact::FindingResolved(_) => {
                finding.resolved = true;
                finding.held = false;
                finding.grant = None;
            }
            _ => return Err("unexpected finding fact".into()),
        }
        Ok(())
    }

    pub(super) fn feedback_pending(&self, ctx: &Context<'_>, operation: &str) -> bool {
        self.findings.values().any(|finding| {
            if finding.resolved || finding.board.is_some() {
                return false;
            }
            finding.feedback(ctx).is_ok_and(|approval| match &finding.atlas {
                None => approval.atlas_operation == operation,
                Some(atlas) => {
                    approval.board_operation == operation && !ctx.withdrawn.contains(&atlas.acknowledgement_ref)
                }
            })
        })
    }
}

impl Finding {
    pub(super) fn phase(&self) -> &'static str {
        if self.resolved {
            "resolved"
        } else if self.board.is_some() {
            "feedback_confirmed"
        } else if self.atlas.is_some() {
            "atlas_confirmed"
        } else if self.regression.is_some() {
            "regression_approved"
        } else if self.grant.is_some() {
            "remediation_authorized"
        } else if self.triage.is_some() {
            "triaged"
        } else {
            "needs_triage"
        }
    }
}
