use serde::{Deserialize, Serialize};

/// How many bytes of each of stdout and stderr the host passes on. The rest is dropped and reported as truncated.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OutputLimit(u64);

impl OutputLimit {
    pub const fn new(bytes: u64) -> Self {
        Self(bytes)
    }

    pub const fn bytes(self) -> u64 {
        self.0
    }
}
