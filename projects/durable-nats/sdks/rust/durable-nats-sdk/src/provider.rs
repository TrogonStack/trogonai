//! Stable identities for effects performed through an external provider.

use sha2::{Digest, Sha256};

const KEY_DOMAIN: &[u8] = b"durable-nats-sdk/provider-key/v1";

/// An opaque, provider-safe key for one logical effect in a durable run.
///
/// The key is stable across retries and worker replacements because it is
/// derived from the configured origin, the root run ID, and the executing
/// child ID. It contains only an ASCII prefix and lowercase hexadecimal
/// characters, so it can be passed to providers that restrict idempotency-key
/// characters.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProviderKey {
    origin: String,
    run_id: String,
    step_id: String,
    token: String,
}

impl ProviderKey {
    /// Derive the key for `step_id` in `run_id` at `origin`.
    ///
    /// Prefer [`crate::context::Context::provider_key`] inside an executing
    /// child, or [`crate::context::Context::provider_key_for_step`] when
    /// reconciling an interrupted child. This constructor is for callers
    /// that already hold those durable identities.
    pub fn from_parts(
        origin: impl Into<String>,
        run_id: impl Into<String>,
        step_id: impl Into<String>,
    ) -> Self {
        let origin = origin.into();
        let run_id = run_id.into();
        let step_id = step_id.into();

        let mut digest = Sha256::new();
        digest.update(KEY_DOMAIN);
        for part in [&origin, &run_id, &step_id] {
            digest.update((part.len() as u64).to_be_bytes());
            digest.update(part.as_bytes());
        }

        Self {
            origin,
            run_id,
            step_id,
            token: format!("dn1_{:x}", digest.finalize()),
        }
    }

    /// The configured origin that scopes this key.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The root workflow run that scopes this key.
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The durable child ID of the executing step.
    pub fn step_id(&self) -> &str {
        &self.step_id
    }

    /// The opaque value to send as the provider's idempotency key.
    pub fn as_str(&self) -> &str {
        &self.token
    }
}

impl std::fmt::Display for ProviderKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.token)
    }
}

impl AsRef<str> for ProviderKey {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

#[cfg(test)]
mod tests {
    use super::ProviderKey;

    #[test]
    fn key_is_stable_bounded_and_provider_safe() {
        let key = ProviderKey::from_parts("orders", "order-42", "order-42/0");
        let same = ProviderKey::from_parts("orders", "order-42", "order-42/0");

        assert_eq!(key, same);
        assert_eq!(key.as_str(), same.as_str());
        assert_eq!(key.origin(), "orders");
        assert_eq!(key.run_id(), "order-42");
        assert_eq!(key.step_id(), "order-42/0");
        assert!(key.as_str().starts_with("dn1_"));
        assert_eq!(key.as_str().len(), 68);
        assert!(key
            .as_str()
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'));
    }

    #[test]
    fn key_changes_with_origin_run_or_step() {
        let base = ProviderKey::from_parts("orders", "order-42", "order-42/0");

        assert_ne!(
            base,
            ProviderKey::from_parts("billing", "order-42", "order-42/0")
        );
        assert_ne!(
            base,
            ProviderKey::from_parts("orders", "order-43", "order-42/0")
        );
        assert_ne!(
            base,
            ProviderKey::from_parts("orders", "order-42", "order-42/1")
        );
    }

    #[test]
    fn part_boundaries_are_unambiguous() {
        assert_ne!(
            ProviderKey::from_parts("ab", "c", "d"),
            ProviderKey::from_parts("a", "bc", "d")
        );
        assert_ne!(
            ProviderKey::from_parts("a", "b", "cd"),
            ProviderKey::from_parts("a", "bc", "d")
        );
    }
}
