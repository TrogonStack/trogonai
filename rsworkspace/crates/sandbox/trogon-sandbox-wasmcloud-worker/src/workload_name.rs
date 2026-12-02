use sha2::{Digest as _, Sha256};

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

const HASH_CHARS: usize = 8;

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
        let keep = DNS_LABEL_MAX - HASH_CHARS - 1;
        let head: String = trimmed.chars().take(keep).collect();
        let head = head.trim_end_matches('-');
        Self(format!("{head}-{}", &digest[..HASH_CHARS]))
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
mod tests {
    use super::*;

    #[test]
    fn a_clean_name_is_kept_verbatim() {
        assert_eq!(WorkloadName::for_attempt("abc123", "2").as_str(), "lease-abc123-a2");
    }

    #[test]
    fn an_unclean_name_is_sanitized_with_a_hash_suffix() {
        let name = WorkloadName::for_attempt("AB_c", "1");
        assert!(name.as_str().starts_with("lease-ab-c-a1-"));
        assert_eq!(name.as_str().len(), "lease-ab-c-a1-".len() + HASH_CHARS);
    }

    #[test]
    fn a_long_name_fits_a_label_and_stays_distinct() {
        let a = WorkloadName::for_attempt(&"x".repeat(80), "1");
        let b = WorkloadName::for_attempt(&format!("{}y", "x".repeat(79)), "1");
        assert!(a.as_str().len() <= DNS_LABEL_MAX);
        assert_ne!(a, b);
        assert!(!a.as_str().ends_with('-') && !a.as_str().starts_with('-'));
    }

    #[test]
    fn sanitized_collisions_are_told_apart_by_the_hash() {
        assert_ne!(
            WorkloadName::for_attempt("a_b", "1"),
            WorkloadName::for_attempt("a.b", "1")
        );
    }
}
