use trogon_session_plan::ManagedReadyPlanIdentity;

pub(super) mod sealed;
impl sealed::Sealed for ManagedReadyPlanIdentity {}

/// Plan fields the Session owner may publish. Callers never supply these as raw strings.
pub trait VerifiedTeamSessionPlan: sealed::Sealed {
    fn session_id(&self) -> &str;
    fn namespace(&self) -> &str;
    fn project_id(&self) -> &str;
    fn agent_id(&self) -> &str;
    fn agent_revision(&self) -> u64;
    fn plan_digest(&self) -> &[u8; 32];
    fn configuration_digest(&self) -> &[u8; 32];
}

impl VerifiedTeamSessionPlan for ManagedReadyPlanIdentity {
    fn session_id(&self) -> &str {
        ManagedReadyPlanIdentity::session_key(self).session_id()
    }

    fn namespace(&self) -> &str {
        ManagedReadyPlanIdentity::session_key(self).namespace().as_str()
    }

    fn project_id(&self) -> &str {
        &ManagedReadyPlanIdentity::project_id(self).value
    }

    fn agent_id(&self) -> &str {
        &ManagedReadyPlanIdentity::agent_revision(self).agent_id
    }

    fn agent_revision(&self) -> u64 {
        ManagedReadyPlanIdentity::agent_revision(self).revision_number
    }

    fn plan_digest(&self) -> &[u8; 32] {
        ManagedReadyPlanIdentity::plan_digest(self)
    }

    fn configuration_digest(&self) -> &[u8; 32] {
        ManagedReadyPlanIdentity::configuration_digest(self)
    }
}
