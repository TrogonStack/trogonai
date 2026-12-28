use trogon_session_plan::ManagedReadyPlanIdentity;

pub(super) mod sealed;
impl sealed::Sealed for ManagedReadyPlanIdentity {}

/// Plan fields a role grant may cite. Callers never supply these as raw strings.
pub trait VerifiedTeamRolePlan: sealed::Sealed {
    fn project_id(&self) -> &str;
    fn agent_id(&self) -> &str;
    fn agent_revision(&self) -> u64;
}

impl VerifiedTeamRolePlan for ManagedReadyPlanIdentity {
    fn project_id(&self) -> &str {
        &ManagedReadyPlanIdentity::project_id(self).value
    }

    fn agent_id(&self) -> &str {
        &ManagedReadyPlanIdentity::agent_revision(self).agent_id
    }

    fn agent_revision(&self) -> u64 {
        ManagedReadyPlanIdentity::agent_revision(self).revision_number
    }
}
