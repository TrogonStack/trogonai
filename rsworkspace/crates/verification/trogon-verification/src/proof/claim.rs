use super::*;

mod evidence;
mod view;
pub use view::ProofView;

/// Current revision only. An old attempt can never bind to its successor.
#[derive(Clone, Debug, Default)]
pub(super) struct Claim {
    pub revision: u64,
    pub author: String,
    pub proposal: ProposeClaim,
    pub admission: Option<AdmitClaim>,
    pub participants: BTreeSet<String>,
    pub questions: BTreeMap<String, Vec<String>>,
    pub clarified: BTreeSet<String>,
    question_keys: BTreeSet<String>,
    remaining: u64,
    routes: BTreeMap<String, Route>,
    issues: BTreeSet<String>,
    accepted: Option<AcceptClaim>,
    publication: Option<PublishGuarantee>,
    closed: Option<Closure>,
    replacement_required: bool,
}

#[derive(Clone, Copy, Debug)]
enum Closure {
    Declined,
    Stopped,
    Refuted,
    Waived,
}

#[derive(Clone, Debug)]
struct Route {
    proposal: ProposeDecomposition,
    implication: Option<String>,
    declined: bool,
}

impl Claim {
    fn new(ctx: &Context<'_>, revision: u64, proposal: &ProposeClaim) -> Self {
        Self {
            revision,
            author: ctx.actor.into(),
            proposal: proposal.clone(),
            participants: BTreeSet::from([ctx.actor.to_owned()]),
            ..Self::default()
        }
    }

    pub(super) fn held(&self, r: &ProofRequirement) -> bool {
        (r.ambiguous && !self.clarified.contains(&r.obligation))
            || self.questions.values().any(|list| list.contains(&r.obligation))
    }

    pub(super) fn active(&self, ctx: &Context<'_>) -> Result<&AdmitClaim, String> {
        let admission = self.admission.as_ref().ok_or("claim lacks admission")?;
        require(
            self.closed.is_none() && !self.replacement_required && self.issues.is_empty() && self.accepted.is_none(),
            "claim is closed or suspended",
        )?;
        require(
            admission.policy == ctx.policy && trusted(ctx, &admission.policy) && trusted(ctx, &self.proposal.manifest),
            "claim policy or input changed",
        )?;
        Ok(admission)
    }

    fn obligation(&self, key: &str) -> Result<&ProofRequirement, String> {
        self.proposal
            .requirements
            .iter()
            .find(|r| r.obligation == key)
            .ok_or_else(|| "unknown obligation".into())
    }
}

impl Proofs {
    pub(super) fn work_live(
        &self,
        ctx: &Context<'_>,
        revision: u64,
        claim: &str,
        requirement: &ProofRequirement,
    ) -> Result<&Claim, String> {
        let c = self.claims.get(claim).ok_or("missing claim")?;
        let a = c.active(ctx)?;
        require(
            c.revision == revision
                && !c.held(requirement)
                && ctx.now < a.deadline
                && trusted(ctx, &requirement.package),
            "work is obsolete, expired or held",
        )?;
        Ok(c)
    }

    fn proposal(&self, ctx: &Context<'_>, p: &ProposeClaim) -> Result<(), String> {
        require(
            trusted(ctx, &p.manifest) && present(&p.objective) && present(&p.domain) && !p.requirements.is_empty(),
            "missing statement, quantified domain or requirements",
        )?;
        let mut tasks = BTreeSet::new();
        let mut ids = BTreeSet::new();
        for r in &p.requirements {
            require(
                present(&r.obligation)
                    && ids.insert(&r.obligation)
                    && valid_token(&r.task)
                    && tasks.insert(&r.task)
                    && !self.grants.contains_key(&r.task)
                    && !self.requests.contains_key(&r.task)
                    && !self.claims.iter().any(|(key, c)| {
                        key != ctx.key && c.proposal.requirements.iter().any(|existing| existing.task == r.task)
                    }),
                "invalid or duplicate obligation or task",
            )?;
            require(
                trusted(ctx, &r.package) && matches!(r.method.as_str(), "tlc" | "lean" | "hydro") && r.allocation > 0,
                "invalid package, method or allocation",
            )?;
            require(
                unique(&r.inventory)
                    && unique(&r.controls)
                    && unique(&r.slots)
                    && r.controls.iter().all(|id| !r.inventory.contains(id)),
                "expected unique inventory, controls and slots",
            )?;
        }
        Ok(())
    }

    pub(super) fn decide_claim(&self, ctx: &Context<'_>, revision: u64, action: &Action) -> Result<Fact, String> {
        if let Action::ProposeClaim(p) = action {
            require(
                revision == 1 && !self.claims.contains_key(ctx.key),
                "claim already exists or wrong initial revision",
            )?;
            self.proposal(ctx, p)?;
            return Ok(Fact::ClaimProposed(p.clone()));
        }
        let c = self.claims.get(ctx.key).ok_or("unknown claim")?;
        require(c.revision == revision, "wrong claim revision")?;
        if ctx.role == "reviewer" {
            require(
                !c.participants.contains(ctx.actor),
                "reviewer participated in this claim",
            )?;
        }
        match action {
            Action::ReviseClaim(next) => {
                require(
                    ctx.actor == c.author && present(&next.reason),
                    "revision requires owner and reason",
                )?;
                let p = next.successor.as_ref().ok_or("missing successor")?;
                self.proposal(ctx, p)?;
                require(
                    p != &c.proposal || c.admission.as_ref().is_some_and(|a| a.policy != ctx.policy),
                    "unchanged proposal",
                )?;
                Ok(Fact::ClaimRevised(next.clone()))
            }
            Action::AdmitClaim(a) => {
                require(c.admission.is_none() && c.closed.is_none(), "claim is not proposed")?;
                require(
                    a.manifest == c.proposal.manifest
                        && trusted(ctx, &a.manifest)
                        && a.policy == ctx.policy
                        && trusted(ctx, &a.policy),
                    "stale admission inputs",
                )?;
                require(
                    a.allowance > 0 && a.attempts > 0 && a.rounds > 0 && ctx.now < a.deadline && present(&a.rationale),
                    "invalid allowance or deadline",
                )?;
                Ok(Fact::ClaimAdmitted(a.clone()))
            }
            Action::DeclineClaim(r) => {
                require(
                    c.admission.is_none() && c.closed.is_none() && present(&r.reason),
                    "claim cannot be declined",
                )?;
                Ok(Fact::ClaimDeclined(r.clone()))
            }
            Action::StopClaim(r) => {
                require(
                    c.admission.is_some() && c.closed.is_none() && c.accepted.is_none() && present(&r.reason),
                    "claim cannot be stopped",
                )?;
                Ok(Fact::ClaimStopped(r.clone()))
            }
            Action::RequireReview(r) => {
                require(
                    c.admission.is_some()
                        && c.closed.is_none()
                        && present(&r.issue)
                        && !c.issues.contains(&r.issue)
                        && present(&r.reason)
                        && unique(&r.references),
                    "missing or repeated review issue",
                )?;
                Ok(Fact::ClaimReviewRequired(r.clone()))
            }
            Action::ResolveReview(r) => {
                require(
                    unique(&r.issues) && r.issues.iter().all(|i| c.issues.contains(i)) && trusted(ctx, &r.resolution),
                    "invalid review resolution",
                )?;
                Ok(Fact::ClaimReviewResolved(r.clone()))
            }
            Action::WithdrawGuarantee(w) => {
                require(
                    c.publication.as_ref().is_some_and(|p| p.publication == w.publication) && present(&w.reason),
                    "wrong publication or missing reason",
                )?;
                Ok(Fact::GuaranteeWithdrawn(w.clone()))
            }
            Action::PublishGuarantee(p) => {
                let accepted = c.accepted.as_ref().ok_or("no accepted claim")?;
                require(
                    c.publication.is_none()
                        && p.decision == accepted.decision
                        && !self.publications.contains(&p.publication),
                    "publication already active or decision mismatch",
                )?;
                require(
                    trusted(ctx, &p.publication) && trusted(ctx, &p.approval) && trusted(ctx, &p.decision),
                    "missing or withdrawn approval",
                )?;
                self.verify_route(ctx.key, accepted, ctx.withdrawn, ctx.policy, Some(ctx.actor))?;
                Ok(Fact::GuaranteePublished(p.clone()))
            }
            _ => self.decide_admitted(ctx, c, action),
        }
    }

    fn decide_admitted(&self, ctx: &Context<'_>, c: &Claim, action: &Action) -> Result<Fact, String> {
        let admission = c.active(ctx)?;
        match action {
            Action::RequestPolicyDecision(q) => {
                require(
                    present(&q.question)
                        && !c.question_keys.contains(&q.question)
                        && present(&q.examples)
                        && unique(&q.obligations),
                    "invalid or duplicate question",
                )?;
                for id in &q.obligations {
                    c.obligation(id)?;
                    require(
                        !c.questions.values().any(|ids| ids.contains(id)),
                        "question already pending",
                    )?;
                }
                Ok(Fact::PolicyQuestionRaised(q.clone()))
            }
            Action::RecordPolicyDecision(a) => {
                require(
                    c.questions.contains_key(&a.question) && trusted(ctx, &a.interpretation) && present(&a.rationale),
                    "no matching policy question or missing interpretation",
                )?;
                Ok(Fact::PolicyQuestionAnswered(a.clone()))
            }
            Action::ProposeDecomposition(p) => {
                require(
                    present(&p.route)
                        && !c.routes.contains_key(&p.route)
                        && trusted(ctx, &p.argument)
                        && !p.children.is_empty(),
                    "invalid or repeated route",
                )?;
                self.check_edges(ctx, p)?;
                Ok(Fact::DecompositionProposed(p.clone()))
            }
            Action::AdoptDecomposition(a) => {
                let r = c.routes.get(&a.route).ok_or("unknown decomposition")?;
                require(
                    !r.declined
                        && r.implication.is_none()
                        && trusted(ctx, &a.implication)
                        && a.argument == r.proposal.argument,
                    "invalid implication",
                )?;
                self.check_edges(ctx, &r.proposal)?;
                Ok(Fact::DecompositionAdopted(a.clone()))
            }
            Action::DeclineDecomposition(d) => {
                let r = c.routes.get(&d.route).ok_or("unknown decomposition")?;
                require(
                    !r.declined && r.implication.is_none() && present(&d.reason),
                    "decomposition already decided or missing reason",
                )?;
                Ok(Fact::DecompositionDeclined(d.clone()))
            }
            Action::AuthorizeWork(a) => {
                let r = c.obligation(&a.obligation)?;
                require(
                    !c.held(r) && trusted(ctx, &r.package) && ctx.now < admission.deadline,
                    "held or expired obligation",
                )?;
                require(
                    r.allocation <= c.remaining
                        && !self.grants.contains_key(&r.task)
                        && !self.requests.contains_key(&r.task),
                    "insufficient budget or duplicate grant",
                )?;
                Ok(Fact::WorkAuthorized(ProofWork {
                    claim: ctx.key.to_owned(),
                    requirement: Some(r.clone()),
                    admission: Some(admission.clone()),
                }))
            }
            Action::AcceptClaim(a) => {
                require(
                    trusted(ctx, &a.decision) && !self.decisions.contains(&a.decision),
                    "invalid decision identity",
                )?;
                self.verify_route(ctx.key, a, ctx.withdrawn, ctx.policy, Some(ctx.actor))?;
                Ok(Fact::ClaimAccepted(a.clone()))
            }
            Action::RefuteClaim(r) => {
                require(
                    trusted(ctx, &r.decision)
                        && !self.decisions.contains(&r.decision)
                        && trusted(ctx, &r.witness)
                        && present(&r.clause),
                    "invalid refutation",
                )?;
                self.verify_refutation(ctx, c, r)?;
                Ok(Fact::ClaimRefuted(r.clone()))
            }
            Action::WaiveClaim(w) => {
                require(
                    unique(&w.unmet) && trusted(ctx, &w.exception) && present(&w.rationale),
                    "invalid exception",
                )?;
                let unmet = self.unmet(c)?;
                require(
                    w.unmet.iter().collect::<BTreeSet<_>>() == unmet,
                    "wrong missing obligations",
                )?;
                Ok(Fact::ClaimWaived(w.clone()))
            }
            _ => Err("invalid claim transition".into()),
        }
    }

    pub(super) fn apply_claim(&mut self, ctx: &Context<'_>, revision: u64, fact: &Fact) -> Result<(), String> {
        if let Fact::ClaimProposed(p) = fact {
            require(revision == 1 && !self.claims.contains_key(ctx.key), "duplicate claim")?;
            self.claims.insert(ctx.key.into(), Claim::new(ctx, revision, p));
            return Ok(());
        }
        let c = self.claims.get_mut(ctx.key).ok_or("missing claim")?;
        if let Fact::ClaimRevised(next) = fact {
            require(c.revision.checked_add(1) == Some(revision), "invalid successor")?;
            *c = Claim::new(ctx, revision, next.successor.as_ref().ok_or("missing successor")?);
            return Ok(());
        }
        require(c.revision == revision, "claim revision mismatch")?;
        match fact {
            Fact::ClaimAdmitted(a) => {
                c.admission = Some(a.clone());
                c.remaining = a.allowance;
            }
            Fact::ClaimDeclined(_) => c.closed = Some(Closure::Declined),
            Fact::ClaimStopped(_) => c.closed = Some(Closure::Stopped),
            Fact::ClaimWaived(_) => c.closed = Some(Closure::Waived),
            Fact::ClaimRefuted(r) => {
                self.decisions.insert(r.decision.clone());
                c.closed = Some(Closure::Refuted);
            }
            Fact::ClaimAccepted(a) => {
                self.decisions.insert(a.decision.clone());
                c.accepted = Some(a.clone());
            }
            Fact::WorkAuthorized(w) => {
                let r = w.requirement.as_ref().ok_or("missing requirement")?;
                c.remaining = c.remaining.checked_sub(r.allocation).ok_or("overspent allowance")?;
                self.grants.insert(r.task.clone(), (revision, w.clone()));
            }
            Fact::PolicyQuestionRaised(q) => {
                c.question_keys.insert(q.question.clone());
                c.questions.insert(q.question.clone(), q.obligations.clone());
            }
            Fact::PolicyQuestionAnswered(a) => {
                let ids = c.questions.remove(&a.question).ok_or("no pending question")?;
                c.clarified.extend(ids);
                c.replacement_required |= a.requires_revision;
            }
            Fact::DecompositionProposed(p) => {
                c.participants.insert(ctx.actor.to_owned());
                c.routes.insert(
                    p.route.clone(),
                    Route {
                        proposal: p.clone(),
                        implication: None,
                        declined: false,
                    },
                );
            }
            Fact::DecompositionAdopted(a) => {
                c.routes.get_mut(&a.route).ok_or("unknown route")?.implication = Some(a.implication.clone())
            }
            Fact::DecompositionDeclined(d) => c.routes.get_mut(&d.route).ok_or("unknown route")?.declined = true,
            Fact::ClaimReviewRequired(r) => {
                c.issues.insert(r.issue.clone());
                c.publication = None;
            }
            Fact::ClaimReviewResolved(r) => {
                for i in &r.issues {
                    c.issues.remove(i);
                }
                c.replacement_required |= r.requires_revision;
                c.accepted = None;
            }
            Fact::GuaranteePublished(p) => {
                self.publications.insert(p.publication.clone());
                c.publication = Some(p.clone());
            }
            Fact::GuaranteeWithdrawn(_) => c.publication = None,
            _ => return Err("unexpected claim event".into()),
        }
        Ok(())
    }
}
