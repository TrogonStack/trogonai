//! The shape of the `PROJECT_MEMBERSHIPS` projection that every reader shares.
//!
//! One key per membership, `{hex(project)}.{hex(principal)}`, whose value is the
//! role text. The projector writes it, and the Agent Vault service and Connector
//! control read it, so the encoding lives here once. A role value that is not
//! one of the known role texts is no role: a reader fails closed on it.

use crate::{PrincipalId, ProjectId, ProjectRole};

/// Key-value bucket the projector maintains and readers consult.
pub const PROJECT_MEMBERSHIP_BUCKET: &str = "PROJECT_MEMBERSHIPS";

/// Lowercase hex of the UTF-8 bytes, the token form of an id in a bucket key or
/// a stream subject.
pub fn hex_token(value: &str) -> String {
    use std::fmt::Write as _;
    value
        .bytes()
        .fold(String::with_capacity(value.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// The bucket key of one membership, from the raw id texts. Readers that carry
/// their own id types call this with `as_str()`.
pub fn membership_key_for(project: &str, principal: &str) -> String {
    format!("{}.{}", hex_token(project), hex_token(principal))
}

/// The bucket key of one membership.
pub fn membership_key(project_id: &ProjectId, principal_id: &PrincipalId) -> String {
    membership_key_for(project_id.as_str(), principal_id.as_str())
}

impl ProjectRole {
    /// Parses a bucket entry value. Anything but an exact role text is `None`.
    pub fn from_bucket_value(value: &[u8]) -> Option<Self> {
        [Self::Administrator, Self::Member]
            .into_iter()
            .find(|role| role.as_str().as_bytes() == value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_is_hex_project_dot_hex_principal() {
        assert_eq!(membership_key_for("a.>", "é"), "612e3e.c3a9");
        let project = ProjectId::parse("p1").unwrap();
        let principal = PrincipalId::parse("alice").unwrap();
        assert_eq!(membership_key(&project, &principal), "7031.616c696365");
    }

    #[test]
    fn dotted_ids_do_not_collide() {
        assert_ne!(membership_key_for("a.b", "c"), membership_key_for("a", "b.c"));
    }

    #[test]
    fn only_exact_role_texts_parse() {
        assert_eq!(
            ProjectRole::from_bucket_value(b"administrator"),
            Some(ProjectRole::Administrator)
        );
        assert_eq!(ProjectRole::from_bucket_value(b"member"), Some(ProjectRole::Member));
        for bad in [&b""[..], b"Administrator", b"admin", b"member ", b"owner"] {
            assert_eq!(ProjectRole::from_bucket_value(bad), None);
        }
    }
}
