//! Request-scoped managed peer permit.
//!
//! The parent builds one permit per request from trusted Session bindings and
//! the Team's currently enrolled peers. This type never caches grants across
//! requests.

mod authorizers;
mod catalog;
mod checks;
mod error;

#[cfg(test)]
mod tests;

pub use error::ManagedPeerPolicyError;

use trogon_peer::{CollaborationRef, EnrollmentIdentity, PeerId};

/// Exact owner, session, collaboration and visible Team destinations for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedPeerPolicy {
    identity: EnrollmentIdentity,
    collaboration: CollaborationRef,
    visible: Vec<PeerId>,
}

impl ManagedPeerPolicy {
    /// Builds a fresh permit. `visible` is the Team's already-enrolled peers for this collaboration.
    /// An empty list is valid for the first enrollment before any peer is retained.
    pub fn new(
        identity: EnrollmentIdentity,
        collaboration: CollaborationRef,
        visible: Vec<PeerId>,
    ) -> Result<Self, ManagedPeerPolicyError> {
        let mut visible = visible;
        visible.sort_by(|left, right| left.as_str().cmp(right.as_str()));
        if visible.windows(2).any(|pair| pair[0].as_str() == pair[1].as_str()) {
            return Err(ManagedPeerPolicyError::DuplicateVisiblePeer);
        }
        Ok(Self {
            identity,
            collaboration,
            visible,
        })
    }

    pub fn identity(&self) -> &EnrollmentIdentity {
        &self.identity
    }

    pub fn collaboration(&self) -> &CollaborationRef {
        &self.collaboration
    }

    pub fn visible(&self) -> &[PeerId] {
        &self.visible
    }

    pub(crate) fn is_visible(&self, peer: &PeerId) -> bool {
        self.visible.iter().any(|candidate| candidate == peer)
    }
}
