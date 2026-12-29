use crate::{
    content_binding::ContentBinding, message_text::MessageText, peer_access::PeerAccess, peer_port_error::PeerPortError,
};
use std::future::Future;
/// Authorize the tenant, seal the text, and return a ClaimCheck that binds stored-byte integrity.
/// The independent semantic fingerprint must use a reviewed keyed construction and remain stable across location and nonce changes.
/// Neither value grants read authority. No production implementation is provided here.
///
/// The backend must durably track every sealed candidate for retention-aware collection.
/// Collection may reclaim only candidates confirmed unreferenced by authoritative message state;
/// it must preserve referenced candidates and bindings whose acceptance remains uncertain.
/// A failed send or append error alone does not establish that a candidate is unreferenced.
pub trait ContentSeal: Send + Sync {
    /// Seal a candidate before the sender's history or pending role record
    /// has committed. A backend may reuse the stored bytes for an identical
    /// tenant, sender, request key and text. Only the owning history decides
    /// acceptance, including the recipient, role and reply correlation.
    fn seal_for_send(
        &self,
        scope: &PeerAccess,
        _key: &trogon_peer::IdempotencyKey,
        text: &MessageText,
    ) -> impl Future<Output = Result<ContentBinding, PeerPortError>> + Send {
        self.seal(scope, text)
    }

    /// For an already accepted key, compute the same tenant-bound fingerprint
    /// as seal without storing another candidate. Backends without a separate
    /// fingerprint operation use the ordinary seal path.
    fn retry_fingerprint(
        &self,
        _scope: &PeerAccess,
        _text: &MessageText,
    ) -> Result<Option<trogon_peer::ContentSemanticFingerprint>, PeerPortError> {
        Ok(None)
    }

    fn seal(
        &self,
        scope: &PeerAccess,
        text: &MessageText,
    ) -> impl Future<Output = Result<ContentBinding, PeerPortError>> + Send;
}
/// Before returning text, independently verify the authenticated scope, ClaimCheck stored-byte integrity,
/// exact opened UTF-8 byte size, and stable semantic fingerprint. Neither digest may substitute for the other.
/// `None` means authorized, confirmed absence or erasure. Infrastructure and key-service failures must remain errors.
pub trait ContentOpen: Send + Sync {
    fn open(
        &self,
        scope: &PeerAccess,
        binding: &ContentBinding,
    ) -> impl Future<Output = Result<Option<MessageText>, PeerPortError>> + Send;
}
