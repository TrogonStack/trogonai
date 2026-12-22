use super::*;

#[derive(Clone, Debug)]
pub(super) enum Phase {
    Available,
    Leased(ProofLease),
    Submitted(String),
    Concluded(ProofConclusion),
    Retired,
}

#[derive(Clone, Debug)]
pub(super) struct Task {
    pub revision: u64,
    pub claim: String,
    pub requirement: ProofRequirement,
    pub admission: AdmitClaim,
    pub phase: Phase,
    pub generation: u64,
    pub checks: BTreeMap<String, AuthorizeCheck>,
    pub(super) contributors: BTreeSet<String>,
}

impl Task {
    pub(super) fn live(&self, ctx: &Context<'_>, generation: u64) -> Result<&ProofLease, String> {
        let Phase::Leased(lease) = &self.phase else {
            return Err("no active lease".into());
        };
        require(
            lease.holder == ctx.actor && lease.generation == generation && ctx.now < lease.expires_at,
            "lease expired or held by another attempt",
        )?;
        Ok(lease)
    }

    pub(super) fn submitted(&self) -> Result<&str, String> {
        match &self.phase {
            Phase::Submitted(artifact) => Ok(artifact),
            _ => Err("no active submission".into()),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Check {
    pub grant: ProofCheckGrant,
    pub revision: u64,
    pub outcome: Option<Fact>,
}

impl Check {
    pub(super) fn decisive(&self, withdrawn: &BTreeSet<String>) -> Result<bool, String> {
        let a = self.grant.authorization.as_ref().ok_or("missing check grant")?;
        require(
            !withdrawn.contains(&self.grant.artifact) && !withdrawn.contains(&a.verifier),
            "submission or verifier withdrawn",
        )?;
        match &self.outcome {
            Some(Fact::ClaimSupportVerified(s)) if !withdrawn.contains(&s.receipt) => Ok(false),
            Some(Fact::CounterexampleVerified(r))
                if !withdrawn.contains(&r.receipt) && !withdrawn.contains(&r.witness) =>
            {
                Ok(true)
            }
            _ => Err("check missing, withdrawn or undecided".into()),
        }
    }
}
