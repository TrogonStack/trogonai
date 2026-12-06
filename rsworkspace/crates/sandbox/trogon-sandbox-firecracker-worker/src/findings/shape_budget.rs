use std::num::NonZeroU32;
use std::str::FromStr;

/// How many CPU-seconds a lease may spend in one suspicious shape before it yields a
/// finding. Counting CPU-seconds rather than requiring a saturated lease means running at a
/// low duty cycle, or on fewer vCPUs, only delays a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapeBudget(NonZeroU32);

impl ShapeBudget {
    pub fn from_seconds(seconds: NonZeroU32) -> Self {
        Self(seconds)
    }

    pub fn seconds(self) -> f64 {
        f64::from(self.0.get())
    }
}

/// The text is not a positive whole number of seconds.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a shape budget is a positive whole number of CPU-seconds, not {0:?}")]
pub struct ShapeBudgetError(String);

impl FromStr for ShapeBudget {
    type Err = ShapeBudgetError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.parse::<NonZeroU32>()
            .map(Self)
            .map_err(|_| ShapeBudgetError(text.to_owned()))
    }
}

#[cfg(test)]
mod tests;
