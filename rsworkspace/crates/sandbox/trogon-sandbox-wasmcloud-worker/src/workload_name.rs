use sha2::{Digest as _, Sha256};

use crate::constants;
use crate::constants::DNS_LABEL_MAX;

/// A workload name that is a valid DNS label, because Desktop also uses it as the ingress host label.
///
/// The raw name is `lease-<full-lease-id>-a<attempt>`. It is lowercased and every character outside
/// `[a-z0-9-]` becomes `-`. Leading and trailing dashes are trimmed. When the result differs from the
/// raw name or exceeds 63 characters, it is cut to 54 characters and `-` plus the first 8 hex digits
/// of the SHA-256 of the raw name is appended, so distinct raw names stay distinct and the result is
/// at most 63 characters. A raw name that is already a valid label of at most 63 characters is kept
/// verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkloadName(String);

impl WorkloadName {
    /// Builds the name for one attempt of a lease.
    pub fn for_attempt(lease_id: &str, attempt: &str) -> Self {
        Self::sanitize(&format!("lease-{lease_id}-a{attempt}"))
    }

    fn sanitize(raw: &str) -> Self {
        let mapped: String = raw
            .chars()
            .map(|c| {
                let c = c.to_ascii_lowercase();
                if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let trimmed = mapped.trim_matches('-');
        if trimmed == raw && trimmed.len() <= DNS_LABEL_MAX {
            return Self(trimmed.to_string());
        }
        let digest = hex::encode(Sha256::digest(raw.as_bytes()));
        let keep = DNS_LABEL_MAX - constants::HASH_CHARS - 1;
        let head: String = trimmed.chars().take(keep).collect();
        let head = head.trim_end_matches('-');
        Self(format!("{head}-{}", &digest[..constants::HASH_CHARS]))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for WorkloadName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests;
