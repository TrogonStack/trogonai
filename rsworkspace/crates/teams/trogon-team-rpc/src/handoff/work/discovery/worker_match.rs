use trogon_team::WorkPhase;
use trogon_team_nats::WorkView;
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams::WorkerMatch;

use super::super::super::opaque;

/// Validated worker match applied to authorized offers before pagination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Criteria {
    role_id: String,
    maximum_budget: u64,
    pub(super) private_ready: bool,
}

/// Require an opaque role, positive budget, and explicit private_ready flag.
pub(super) fn parse(worker_match: &WorkerMatch) -> Result<Criteria, Error> {
    let role_id = worker_match
        .role_id
        .as_deref()
        .filter(|role| opaque(role))
        .ok_or(Error::InvalidInput)?;
    let maximum_budget = worker_match
        .maximum_budget
        .filter(|budget| *budget > 0)
        .ok_or(Error::InvalidInput)?;
    let private_ready = worker_match.private_ready.ok_or(Error::InvalidInput)?;
    Ok(Criteria {
        role_id: role_id.to_owned(),
        maximum_budget,
        private_ready,
    })
}

impl Criteria {
    pub(super) fn matches(&self, view: &WorkView, private_head: Option<&str>) -> bool {
        let Some((role, budget, correlation)) = offer_terms(view) else {
            return false;
        };
        if role != self.role_id || budget > self.maximum_budget {
            return false;
        }
        if self.private_ready {
            private_head == Some(correlation)
        } else {
            view.snapshot.private_recipient.is_none()
        }
    }
}

pub(super) fn offer_terms(view: &WorkView) -> Option<(&str, u64, &str)> {
    match view.phase() {
        WorkPhase::Offered {
            role,
            budget,
            correlation,
            ..
        }
        | WorkPhase::Claimed {
            role,
            offer_budget: budget,
            correlation,
            ..
        } => Some((role.as_str(), budget.get(), correlation.as_str())),
        WorkPhase::Missing | WorkPhase::Completed { .. } | WorkPhase::Cancelled { .. } => None,
    }
}
