use std::fmt;
use std::str::FromStr;

/// What the worker does with the lease findings it computes from hardware counters.
///
/// Only observation exists so far: findings are logged and exported as metrics, and no
/// lease is throttled, paused or released because of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LeaseEnforcement {
    /// No findings are computed.
    #[default]
    Off,
    /// Findings are logged and counted, and nothing acts on them.
    Observe,
}

impl LeaseEnforcement {
    pub fn computes_findings(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// The text named no [`LeaseEnforcement`] variant.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown lease enforcement {0:?}: expected off or observe")]
pub struct LeaseEnforcementError(String);

impl FromStr for LeaseEnforcement {
    type Err = LeaseEnforcementError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "off" => Ok(Self::Off),
            "observe" => Ok(Self::Observe),
            other => Err(LeaseEnforcementError(other.to_owned())),
        }
    }
}

impl fmt::Display for LeaseEnforcement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Off => "off",
            Self::Observe => "observe",
        })
    }
}

#[cfg(test)]
mod tests;
