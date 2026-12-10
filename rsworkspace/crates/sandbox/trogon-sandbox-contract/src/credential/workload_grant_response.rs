use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::ShortLivedToken;

/// A signed grant. Spend it once, at once, at its audience; never cache it.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkloadGrantResponse {
    pub grant: ShortLivedToken,
    pub expires_at: SystemTime,
}
