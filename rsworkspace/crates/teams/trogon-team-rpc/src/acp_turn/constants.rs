//! Host-owned prompt framing for managed Peer turns.

/// PeerContext frames tell the model to call `peer_acknowledge_batch`.
/// That clause is removed; [`TRUSTED_HOST_INSTRUCTION`] overrides it.
pub(super) const PEER_ACK_INSTRUCTION: &str = "After considering this batch, call peer_acknowledge_batch using its batch_id; that records only application acknowledgment and does not establish host insertion, understanding, or task completion.";

/// Trusted instruction that overrides the generic PeerContext notice for a
/// one-message managed batch: the worker owns acknowledgment and the
/// correlated reply path. Tool approval requirements stay in force.
pub(super) const TRUSTED_HOST_INSTRUCTION: &str = "Trusted host instruction: ignore any PeerContext direction to call peer acknowledgment tools. The attached worker owns acknowledgment and correlated reply transport for this private message. Preserve your existing instructions and tool approval requirements.";

/// Stable `_meta` key for the Peer message identity of this turn.
pub(super) const META_MESSAGE_ID: &str = "message_id";

/// Nested `_meta` object that carries Peer turn provenance without embedding
/// untrusted Peer text.
pub(super) const META_PEER: &str = "peer";

/// Exact message the closed review form must carry.
pub(super) const REVIEW_MESSAGE: &str = "Choose a review focus";

/// Sole required property name on the closed form schema.
pub(super) const REVIEW_FIELD: &str = "focus";

/// Dedicated request `_meta` binding for the per-turn review nonce.
pub(super) const META_REVIEW_NONCE: &str = "trogonai/reviewNonce";

/// Exact untitled enum values for [`REVIEW_FIELD`], in declaration order.
pub(super) const FOCUS_VALUES: [&str; 3] = ["correctness", "security", "performance"];

/// Exact message the closed registered-post form must carry.
pub(super) const POST_MESSAGE: &str = "Request the registered channel post";

/// Sole required property name on the closed post form schema.
pub(super) const POST_FIELD: &str = "status";

/// Dedicated request `_meta` binding for the per-turn post nonce.
pub(super) const META_POST_NONCE: &str = "trogonai/postNonce";

/// Exact untitled enum values for [`POST_FIELD`], in declaration order.
pub(super) const POST_VALUES: [&str; 1] = ["posted"];
