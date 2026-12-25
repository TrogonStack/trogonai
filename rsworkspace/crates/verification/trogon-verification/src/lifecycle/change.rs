use super::*;

#[derive(Debug, Clone)]
pub(super) struct Change {
    pub author: String,
    pub design: OpenChange,
    approval: Option<ApproveDesign>,
    request: Option<RequestImplementation>,
    issue: Option<LinkIssue>,
    attempts: u64,
    epochs: BTreeMap<String, u64>,
    active: Option<(StartPatchAttempt, u64)>,
    pub patch: Option<SubmitPatch>,
    source: Option<AcceptSource>,
    candidate: Option<ConfirmCandidate>,
    declined: bool,
    closed: bool,
}

impl Change {
    fn new(ctx: &Context<'_>, design: &OpenChange) -> Self {
        Self {
            author: ctx.actor.to_owned(),
            design: design.clone(),
            approval: None,
            request: None,
            issue: None,
            attempts: 0,
            epochs: BTreeMap::new(),
            active: None,
            patch: None,
            source: None,
            candidate: None,
            declined: false,
            closed: false,
        }
    }

    fn open(&self, ctx: &Context<'_>) -> Result<(), String> {
        require(
            !self.closed && !self.declined && self.design.policy_ref == ctx.policy,
            "inactive design",
        )?;
        current(
            ctx,
            &[&self.design.design_ref, &self.design.gate_ref, &self.design.policy_ref],
        )
    }

    fn request(&self) -> Result<&RequestImplementation, String> {
        self.request
            .as_ref()
            .ok_or_else(|| "implementation not requested".into())
    }

    fn reviewable(&self, ctx: &Context<'_>, patch_ref: &str) -> Result<&SubmitPatch, String> {
        let patch = self.patch.as_ref().ok_or("no submitted patch")?;
        require(
            patch.principal_id != ctx.actor && patch.patch_ref == patch_ref,
            "invalid code review",
        )?;
        Ok(patch)
    }

    fn check_attempt(&self, ctx: &Context<'_>, packet: &StartPatchAttempt) -> Result<(), String> {
        let request = self.request()?;
        let issue = self.issue.as_ref().ok_or("no Board link")?;
        let epoch = self.epochs.get(&packet.board_task_id).copied().unwrap_or_default();
        require(
            self.active.is_none() && self.patch.is_none() && self.attempts < request.max_attempts,
            "patch attempt unavailable",
        )?;
        require(
            packet.epoch > epoch && packet.issue_ref == issue.issue_ref && packet.base_ref == request.base_ref,
            "stale Board epoch or changed assignment",
        )?;
        require(
            ctx.now < packet.expires_at && packet.expires_at <= request.deadline,
            "invalid Board lease",
        )?;
        current(
            ctx,
            &[
                &packet.claim_ref,
                &packet.profile_ref,
                &issue.issue_ref,
                &issue.link_ref,
            ],
        )
    }

    fn check_submission(&self, ctx: &Context<'_>, packet: &SubmitPatch) -> Result<(), String> {
        let (attempt, started) = self.active.as_ref().ok_or("no active attempt")?;
        require(
            packet.board_task_id == attempt.board_task_id
                && packet.epoch == attempt.epoch
                && packet.launch_key == attempt.launch_key
                && packet.principal_id == attempt.principal_id,
            "patch from a different Board attempt",
        )?;
        require(
            *started <= packet.accepted_at && packet.accepted_at <= ctx.now && packet.accepted_at < attempt.expires_at,
            "patch outside Board lease",
        )?;
        current(
            ctx,
            &[
                &attempt.claim_ref,
                &packet.completion_ref,
                &packet.run_ref,
                &packet.patch_ref,
                &packet.controls_ref,
                &packet.source_ref,
            ],
        )
    }
}

impl Lifecycle {
    fn check_opening(&self, ctx: &Context<'_>, packet: &OpenChange) -> Result<(), String> {
        require(
            !self.changes.contains_key(ctx.key) && packet.policy_ref == ctx.policy,
            "existing change or wrong policy",
        )?;
        require(
            inventory(&packet.design_claims)
                && inventory(&packet.implementation_claims)
                && packet
                    .design_claims
                    .iter()
                    .chain(&packet.implementation_claims)
                    .all(|id| crate::valid_token(id))
                && packet
                    .design_claims
                    .iter()
                    .all(|id| !packet.implementation_claims.contains(id)),
            "gate requires different design and source obligations",
        )?;
        require(
            self.successors.get(ctx.key).map(String::as_str).unwrap_or_default() == packet.predecessor_id,
            "wrong successor reservation",
        )?;
        self.check_feedback(ctx, packet)?;
        current(ctx, &[&packet.design_ref, &packet.gate_ref, &packet.policy_ref])
    }

    fn check_claims(&self, ids: &[String], subject: &str, published: &Published<'_>) -> Result<(), String> {
        require(
            ids.iter().all(|id| !self.claim_held(id) && published(id, subject)),
            "unverified or held obligation",
        )
    }

    fn checked_design(&self, ctx: &Context<'_>, change: &Change, published: &Published<'_>) -> Result<(), String> {
        change.open(ctx)?;
        let approval = change.approval.as_ref().ok_or("missing design approval")?;
        self.check_claims(&change.design.design_claims, &change.design.design_ref, published)?;
        current(ctx, &[&approval.approval_ref])?;
        if let Some(request) = &change.request {
            current(ctx, &[&request.base_ref, &request.contract_ref])?;
        }
        Ok(())
    }

    fn check_source(
        &self,
        ctx: &Context<'_>,
        change: &Change,
        candidate: &ConfirmCandidate,
        published: &Published<'_>,
    ) -> Result<(), String> {
        self.checked_design(ctx, change, published)?;
        let source = change.source.as_ref().ok_or("no integrated source")?;
        let patch = change.patch.as_ref().ok_or("missing submitted patch")?;
        require(
            candidate.design_ref == change.design.design_ref && candidate.source_ref == source.source_ref,
            "candidate references another design or source",
        )?;
        if let Some(issue) = &change.issue {
            current(ctx, &[&issue.issue_ref, &issue.link_ref])?;
        }
        current(
            ctx,
            &[
                &candidate.candidate_ref,
                &candidate.packet_ref,
                &source.source_ref,
                &source.patch_ref,
                &source.review_ref,
                &source.replay_ref,
                &patch.completion_ref,
                &patch.controls_ref,
                &patch.run_ref,
            ],
        )?;
        self.check_claims(&change.design.implementation_claims, &source.source_ref, published)
    }

    pub(super) fn qualified_change(
        &self,
        ctx: &Context<'_>,
        plan: &ReleasePlan,
        published: &Published<'_>,
    ) -> Result<&Change, String> {
        let change = self.changes.get(&plan.change_id).ok_or("unknown change")?;
        let candidate = change.candidate.as_ref().ok_or("no current candidate")?;
        require(
            plan.candidate_ref == candidate.candidate_ref && plan.source_ref == candidate.source_ref,
            "release differs from verified candidate",
        )?;
        self.check_source(ctx, change, candidate, published)?;
        Ok(change)
    }

    pub(super) fn check_change(&self, ctx: &Context<'_>, fact: &Fact, published: &Published<'_>) -> Result<(), String> {
        if let Fact::ChangeOpened(packet) = fact {
            return self.check_opening(ctx, packet);
        }
        let change = self.changes.get(ctx.key).ok_or("unknown change")?;
        if let Fact::PatchAttemptEnded(packet) = fact {
            return require(
                change
                    .active
                    .as_ref()
                    .is_some_and(|(a, _)| a.launch_key == packet.launch_key),
                "unknown patch attempt",
            );
        }
        require(!change.closed, "change closed")?;
        match fact {
            Fact::ChangeStopped(_) => return Ok(()),
            Fact::ChangeSuperseded(p) => {
                return require(
                    crate::valid_token(&p.successor_id)
                        && !self.successors.contains_key(&p.successor_id)
                        && !self.changes.contains_key(&p.successor_id),
                    "unavailable successor",
                );
            }
            Fact::CandidateInvalidated(p) => {
                return require(
                    change
                        .candidate
                        .as_ref()
                        .is_some_and(|c| c.candidate_ref == p.candidate_ref),
                    "obsolete candidate",
                );
            }
            _ => {}
        }
        change.open(ctx)?;
        match fact {
            Fact::DesignApproved(p) => {
                require(
                    change.author != ctx.actor && change.approval.is_none() && p.design_ref == change.design.design_ref,
                    "invalid design review",
                )?;
                current(ctx, &[&p.approval_ref])?;
                self.check_claims(&change.design.design_claims, &p.design_ref, published)
            }
            Fact::DesignDeclined(p) => require(
                change.author != ctx.actor && change.approval.is_none() && p.design_ref == change.design.design_ref,
                "invalid design review",
            ),
            Fact::PatchReturned(p) => {
                change.reviewable(ctx, &p.patch_ref)?;
                require(
                    change.candidate.is_none(),
                    "invalidate candidate before returning patch",
                )
            }
            Fact::CandidateConfirmed(p) => {
                require(
                    change.candidate.is_none() && !self.candidates.contains(&p.candidate_ref),
                    "candidate already exists",
                )?;
                self.check_source(ctx, change, p, published)
            }
            _ => {
                self.checked_design(ctx, change, published)?;
                match fact {
                    Fact::ImplementationRequested(p) => {
                        require(
                            change.request.is_none() && p.max_attempts > 0 && p.deadline > ctx.now,
                            "invalid or duplicate implementation request",
                        )?;
                        current(ctx, &[&p.base_ref, &p.contract_ref])
                    }
                    Fact::IssueLinked(p) => require(
                        change.issue.is_none()
                            && p.request_key == change.request()?.request_key
                            && (change.design.issue_ref.is_empty() || p.issue_ref == change.design.issue_ref),
                        "wrong Board link",
                    ),
                    Fact::PatchAttemptStarted(p) => change.check_attempt(ctx, p),
                    Fact::PatchSubmitted(p) => change.check_submission(ctx, p),
                    Fact::SourceAccepted(p) => {
                        let patch = change.reviewable(ctx, &p.patch_ref)?;
                        require(
                            change.source.is_none() && patch.source_ref == p.source_ref,
                            "unreviewed source",
                        )?;
                        current(
                            ctx,
                            &[
                                &p.review_ref,
                                &p.replay_ref,
                                &p.source_ref,
                                &patch.patch_ref,
                                &patch.controls_ref,
                                &patch.completion_ref,
                                &patch.run_ref,
                            ],
                        )
                    }
                    _ => Err("unexpected change fact".into()),
                }
            }
        }
    }

    pub(super) fn fold_change(&mut self, ctx: &Context<'_>, fact: &Fact) -> Result<(), String> {
        if let Fact::ChangeOpened(p) = fact {
            require(!self.changes.contains_key(ctx.key), "duplicate change")?;
            if !p.example_ref.is_empty() {
                self.used_feedback.insert(p.example_ref.clone());
            }
            self.changes.insert(ctx.key.to_owned(), Change::new(ctx, p));
            return Ok(());
        }
        let change = self.changes.get_mut(ctx.key).ok_or("missing change")?;
        match fact {
            Fact::DesignApproved(p) => change.approval = Some(p.clone()),
            Fact::DesignDeclined(_) => change.declined = true,
            Fact::ImplementationRequested(p) => change.request = Some(p.clone()),
            Fact::IssueLinked(p) => change.issue = Some(p.clone()),
            Fact::PatchAttemptStarted(p) => {
                change.attempts = change.attempts.checked_add(1).ok_or("too many attempts")?;
                change.epochs.insert(p.board_task_id.clone(), p.epoch);
                change.active = Some((p.clone(), ctx.now));
            }
            Fact::PatchAttemptEnded(_) => change.active = None,
            Fact::PatchSubmitted(p) => {
                change.patch = Some(p.clone());
                change.active = None;
            }
            Fact::PatchReturned(_) => {
                change.patch = None;
                change.source = None;
            }
            Fact::SourceAccepted(p) => change.source = Some(p.clone()),
            Fact::CandidateConfirmed(p) => {
                change.candidate = Some(p.clone());
                self.candidates.insert(p.candidate_ref.clone());
            }
            Fact::CandidateInvalidated(_) => change.candidate = None,
            Fact::ChangeSuperseded(p) => {
                change.closed = true;
                self.successors.insert(p.successor_id.clone(), ctx.key.to_owned());
            }
            Fact::ChangeStopped(_) => change.closed = true,
            _ => return Err("unexpected change fact".into()),
        }
        Ok(())
    }

    pub(super) fn change_pending(&self, ctx: &Context<'_>, operation: &str, published: &Published<'_>) -> bool {
        self.changes.values().any(|change| {
            let Some(request) = &change.request else { return false };
            let pending = (request.request_key == operation && change.issue.is_none())
                || change.active.as_ref().is_some_and(|(attempt, _)| {
                    attempt.launch_key == operation
                        && attempt.expires_at > ctx.now
                        && current(ctx, &[&attempt.claim_ref, &attempt.profile_ref, &attempt.issue_ref]).is_ok()
                });
            pending && request.deadline > ctx.now && self.checked_design(ctx, change, published).is_ok()
        })
    }
}

impl Change {
    pub(super) fn phase(&self) -> &'static str {
        if self.closed {
            "closed"
        } else if self.declined {
            "declined"
        } else if self.candidate.is_some() {
            "candidate_confirmed"
        } else if self.source.is_some() {
            "source_accepted"
        } else if self.patch.is_some() {
            "patch_submitted"
        } else if self.active.is_some() {
            "implementing"
        } else if self.issue.is_some() {
            "issue_linked"
        } else if self.request.is_some() {
            "implementation_requested"
        } else if self.approval.is_some() {
            "design_approved"
        } else {
            "design_review"
        }
    }
}
