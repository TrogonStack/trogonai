//! Trusted, fixed review focus for a managed Peer turn.
//!
//! Only these three values may become host instructions. They never grant
//! tools or change approval requirements.

/// Validated signed review choice routed into a managed ACP prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReviewFocus {
    Correctness,
    Security,
    Performance,
}

impl ReviewFocus {
    /// Wire value from TeamInputService `choice`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Correctness => "correctness",
            Self::Security => "security",
            Self::Performance => "performance",
        }
    }

    /// Parse a closed choice. Unrecognized values fail closed at the caller.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "correctness" => Some(Self::Correctness),
            "security" => Some(Self::Security),
            "performance" => Some(Self::Performance),
            _ => None,
        }
    }

    /// Trusted host sentence for this focus. Does not grant tools.
    pub(super) const fn instruction(self) -> &'static str {
        match self {
            Self::Correctness => {
                "Trusted review focus: prioritize correctness. This focus does not grant tools or change approval requirements."
            }
            Self::Security => {
                "Trusted review focus: prioritize security. This focus does not grant tools or change approval requirements."
            }
            Self::Performance => {
                "Trusted review focus: prioritize performance. This focus does not grant tools or change approval requirements."
            }
        }
    }
}

#[cfg(test)]
mod tests;
