use serde::{Deserialize, Serialize};

/// The tightest limits among the live workers of a provider.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct OfferingLimits {
    pub max_lifetime_seconds: Option<u32>,
}
