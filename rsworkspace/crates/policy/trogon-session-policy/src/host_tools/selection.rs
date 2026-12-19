use serde::Deserialize;

use super::ReviewPlan;
use crate::{ModelPurpose, SessionPolicy};

/// A client can request registered IDs. Only the host chooses policy, grants and routes.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewSelection {
    #[serde(default)]
    policy: String,
    #[serde(default)]
    decision_model: String,
    #[serde(default)]
    review_model: String,
}

impl ReviewSelection {
    /// Check the selected host profile before admission. Never resolve a URL or execute an ID.
    /// Omitted fields retain the host defaults. A requested reviewer must run on every call.
    #[must_use]
    pub fn matches(&self, profile: &str, session: &SessionPolicy, plan: ReviewPlan) -> bool {
        let agrees = |id: &str, purpose, enabled| {
            id.is_empty() || (enabled && session.route(purpose).is_some_and(|route| route.model() == id))
        };
        (self.policy.is_empty() || self.policy == profile)
            && agrees(
                &self.decision_model,
                ModelPurpose::DecisionReviewer,
                matches!(
                    plan,
                    ReviewPlan::DecisionModel | ReviewPlan::Both | ReviewPlan::DecisionThenLanguageModel
                ),
            )
            && agrees(
                &self.review_model,
                ModelPurpose::Reviewer,
                matches!(plan, ReviewPlan::LanguageModel | ReviewPlan::Both),
            )
    }
}
