use crate::{
    catalog_ports::PeerCatalog, peer_access::PeerAccess, peer_port_error::PeerPortError, work_limit::WorkLimit,
};
use trogon_peer::{CollaborationRef, PeerId};

use super::ManagedPeerPolicy;

impl PeerCatalog for ManagedPeerPolicy {
    async fn page(
        &self,
        scope: &PeerAccess,
        collaboration: &CollaborationRef,
        after: Option<&PeerId>,
        limit: WorkLimit,
    ) -> Result<Vec<PeerId>, PeerPortError> {
        if scope.owner() != self.identity.owner() || collaboration != &self.collaboration {
            return Err(PeerPortError::Denied);
        }
        Ok(self
            .visible
            .iter()
            .filter(|peer| after.is_none_or(|cursor| peer.as_str() > cursor.as_str()))
            .take(limit.get())
            .cloned()
            .collect())
    }
}
