use crate::peer_application_error::PeerApplicationError;
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_peer::PeerId;
pub type ApplicationResult<T, S> =
    Result<T, PeerApplicationError<<S as StreamRead<PeerId>>::Error, <S as StreamAppend<PeerId>>::Error>>;
pub struct PeerApplication<S, P, C, Content, Cache, Ids, Catalog> {
    pub(crate) store: S,
    pub(crate) policy: P,
    pub(crate) clock: C,
    pub(crate) content: Content,
    pub(crate) cache: Cache,
    pub(crate) ids: Ids,
    pub(crate) catalog: Catalog,
    pub(crate) batch_size: usize,
}
impl<S, P, C, Content, Cache, Ids, Catalog> PeerApplication<S, P, C, Content, Cache, Ids, Catalog> {
    pub fn new(store: S, policy: P, clock: C, content: Content, cache: Cache, ids: Ids, catalog: Catalog) -> Self {
        Self {
            store,
            policy,
            clock,
            content,
            cache,
            ids,
            catalog,
            batch_size: trogon_peer_context::MAX_MESSAGES,
        }
    }

    /// Keep one acknowledgment per autonomous turn. A reconnect still
    /// replays any batch prepared before this policy took effect intact.
    #[must_use]
    pub fn single_message_batches(mut self) -> Self {
        self.batch_size = 1;
        self
    }
}
