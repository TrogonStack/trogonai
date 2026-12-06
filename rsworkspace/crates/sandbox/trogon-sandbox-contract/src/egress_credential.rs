use serde::{Deserialize, Serialize};

use crate::PullSecretId;

/// A credential a domain rule added to an allowed request, named but never valued.
///
/// `Transform` is the credential fetched for a transform rule, by its pull secret, and `OidcToken` the identity
/// token minted for a forward rule.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EgressCredential {
    Transform { pull_secret_id: PullSecretId },
    OidcToken,
}
