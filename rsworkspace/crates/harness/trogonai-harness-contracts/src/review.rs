//! What an automatic permission reviewer says about a call: how risky it is and
//! why. These sit here so a host told about a reviewer's approval can carry them.

mod constants;
pub use constants::MAX_RATIONALE_BYTES;

/// How much damage the reviewed call could do if it is wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Risk {
    /// Nothing outside the workspace, nothing destroyed.
    Low,
    /// Recoverable damage, or a narrow reach outside the workspace.
    Medium,
    /// Damage a person would have to undo by hand.
    High,
    /// Damage a person could not undo.
    Critical,
}

impl Risk {
    /// Every level, weakest first, in the order a reviewer is shown them.
    pub const EVERY: [Self; 4] = [Self::Low, Self::Medium, Self::High, Self::Critical];

    /// The name this level answers to on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }

    /// Reads a level a reviewer named, or refuses a name that is not one.
    #[must_use]
    pub fn from_wire(name: &str) -> Option<Self> {
        match name {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "critical" => Some(Self::Critical),
            _ => None,
        }
    }
}

/// A rationale is present and short enough to sit in a prompt or a trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RationaleError {
    /// The reviewer returned nothing to explain itself with.
    #[error("a review rationale cannot be empty")]
    Empty,
    /// The reviewer wrote past [`MAX_RATIONALE_BYTES`].
    #[error("a review rationale cannot exceed {} bytes", MAX_RATIONALE_BYTES)]
    TooLong,
}

/// The reviewer's own words about why it decided what it decided.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Rationale(String);

impl Rationale {
    /// Accepts a rationale that is neither empty nor over the byte bound.
    pub fn parse(text: &str) -> Result<Self, RationaleError> {
        Self::check(text)?;
        Ok(Self(text.to_owned()))
    }

    fn check(text: &str) -> Result<(), RationaleError> {
        if text.is_empty() {
            return Err(RationaleError::Empty);
        }
        if text.len() > MAX_RATIONALE_BYTES {
            return Err(RationaleError::TooLong);
        }
        Ok(())
    }

    /// The rationale text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Takes ownership of text that is already owned, such as a rationale decoded
/// off the wire, without copying it.
impl TryFrom<String> for Rationale {
    type Error = RationaleError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::check(&text)?;
        Ok(Self(text))
    }
}

impl core::fmt::Display for Rationale {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(&self.0)
    }
}
