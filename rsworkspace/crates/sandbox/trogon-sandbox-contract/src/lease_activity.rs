use serde::{Deserialize, Serialize};

use crate::egress_record::is_zero;

use crate::DestinationActivity;
use crate::constants::MAX_ACTIVITY_DESTINATIONS;

/// A bounded summary of what a lease did recently, shown to a decider with each question.
///
/// It lists at most [`MAX_ACTIVITY_DESTINATIONS`] destinations, the most recently seen first, and counts the rest in
/// `omitted`.
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LeaseActivity {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub destinations: Vec<DestinationActivity>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub omitted: u64,
}

impl LeaseActivity {
    /// Keeps the first [`MAX_ACTIVITY_DESTINATIONS`] of `destinations`, which the caller orders most recent first,
    /// out of `tracked` destinations in all, and counts the others as omitted.
    pub fn new(mut destinations: Vec<DestinationActivity>, tracked: usize) -> Self {
        destinations.truncate(MAX_ACTIVITY_DESTINATIONS);
        let omitted = tracked.saturating_sub(destinations.len());
        Self {
            destinations,
            omitted: u64::try_from(omitted).unwrap_or(u64::MAX),
        }
    }
}
