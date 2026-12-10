use std::time::SystemTime;

use trogon_key_management::VerificationKey;

use crate::constants::{MAX_PUBLISHED_KEYS, PUBLISH_LEAD, RETAIN_AFTER_RETIREMENT};

/// Which version signs now and which versions a verifier must see.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct KeySelection<'a> {
    pub(crate) signing: &'a VerificationKey,
    /// Oldest first; always includes `signing`.
    pub(crate) published: &'a [VerificationKey],
}

/// Chooses from the provider's versions, oldest first.
///
/// A version signs once it has been published for [`PUBLISH_LEAD`], so every
/// verifier's cached key set already holds it; version 1 signs at once,
/// since nothing can have cached its absence. The waiver follows the version
/// number, not the list position: once version 1 is trimmed, the oldest held
/// version may still be in its lead. A version that stopped
/// signing stays published for [`RETAIN_AFTER_RETIREMENT`], and every newer
/// version is published while it waits its turn. Over the cap, the oldest
/// retired versions go first, then the furthest-out waiting ones.
pub(crate) fn select_keys(versions: &[VerificationKey], now: SystemTime) -> Option<KeySelection<'_>> {
    let activation = |index: usize| {
        let key = &versions[index];
        let created = key.created_at();
        if key.version().get() == 1 {
            Some(created)
        } else {
            created.checked_add(PUBLISH_LEAD)
        }
    };
    let signing = (0..versions.len())
        .rev()
        .find(|&index| activation(index).is_some_and(|at| at <= now))?;
    // A version retires when the next one activates.
    let retained_from = (0..signing)
        .find(|&index| {
            activation(index + 1)
                .and_then(|retired| retired.checked_add(RETAIN_AFTER_RETIREMENT))
                .is_some_and(|until| until > now)
        })
        .unwrap_or(signing);
    let start = retained_from
        .max(versions.len().saturating_sub(MAX_PUBLISHED_KEYS))
        .min(signing);
    let end = versions.len().min(start + MAX_PUBLISHED_KEYS);
    Some(KeySelection {
        signing: &versions[signing],
        published: &versions[start..end],
    })
}

#[cfg(test)]
mod tests;
