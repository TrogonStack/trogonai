use std::fmt;
use std::str::FromStr;

/// The lease operation named by the subject terminal and used to match
/// broker grants to the exact publish subject this client will use.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum JournalLeaseOperation {
    Seal,
    Open,
}

impl JournalLeaseOperation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Seal => "seal",
            Self::Open => "open",
        }
    }
}

impl fmt::Display for JournalLeaseOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for JournalLeaseOperation {
    type Err = JournalLeaseOperationError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "seal" => Ok(Self::Seal),
            "open" => Ok(Self::Open),
            _ => Err(JournalLeaseOperationError::Unknown),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum JournalLeaseOperationError {
    #[error("journal lease operation must be seal or open")]
    Unknown,
}
