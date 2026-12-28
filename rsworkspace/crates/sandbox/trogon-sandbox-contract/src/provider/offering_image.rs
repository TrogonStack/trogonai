use crate::ImageKind;
use serde::{Deserialize, Serialize};

/// The images every live worker of a provider boots.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct OfferingImage {
    /// Empty when the workers do not all state their kinds.
    pub kinds: Vec<ImageKind>,
    pub default: Option<String>,
}
