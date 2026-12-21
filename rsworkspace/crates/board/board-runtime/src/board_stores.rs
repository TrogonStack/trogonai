use crate::{Store, board_id};
use anyhow::{Result, ensure};
use async_nats::jetstream;
use std::{borrow::Cow, collections::BTreeMap, sync::Arc};
use tokio::sync::OnceCell;

pub(super) struct BoardStores {
    local: Store,
    peers: BTreeMap<String, Peer>,
}

struct Peer {
    context: jetstream::Context,
    store: OnceCell<Store>,
}

impl Store {
    /// Associates boards in this tenant with their JetStream stores.
    /// The deployment supplies these routes. An RPC caller can select a board
    /// but cannot supply a connection or change its storage authority.
    pub fn with_board_routes(mut self, routes: impl IntoIterator<Item = (String, jetstream::Context)>) -> Result<Self> {
        ensure!(self.board_stores.is_none(), "board store routes already configured");
        let mut peers = BTreeMap::new();
        for (board, context) in routes {
            board_id(&board)?;
            let peer = Peer {
                context,
                store: OnceCell::new(),
            };
            ensure!(peers.insert(board, peer).is_none(), "duplicate board store route");
        }
        if !peers.is_empty() {
            self.board_stores = Some(Arc::new(BoardStores {
                local: self.clone(),
                peers,
            }));
        }
        Ok(self)
    }

    /// Opens the board's configured store on first use. A failed open can be retried.
    pub async fn for_board(&self, board: &str) -> Result<&Store> {
        let Some(routes) = &self.board_stores else {
            return Ok(self);
        };
        let Some(peer) = routes.peers.get(board) else {
            return Ok(&routes.local);
        };
        let tenant_id = self.tenant_id.clone();
        let supervision_writes = self.supervision_writes;
        let live_run_details = self.live_run_details;
        peer.store
            .get_or_try_init(|| {
                Box::pin(async move {
                    Ok(Self::open(peer.context.clone())
                        .await?
                        .with_tenant_id(tenant_id)
                        .with_supervision_writes(supervision_writes)
                        .with_live_run_details(live_run_details))
                })
            })
            .await
    }

    /// The tenant's own store, whichever board a request was scoped to.
    /// Tenant-owned streams, such as gateway ingress bindings and poison
    /// records, always live here.
    pub(crate) fn tenant_store(&self) -> &Store {
        self.board_stores.as_ref().map_or(self, |routes| &routes.local)
    }

    /// Whether this board's durable events are in the tenant's own store.
    /// Peer-routed boards have no trigger consumer yet, so their import
    /// processing stays disabled until one exists.
    pub(crate) fn is_tenant_local_board(&self, board: &str) -> bool {
        self.board_stores
            .as_ref()
            .is_none_or(|routes| !routes.peers.contains_key(board))
    }

    /// Selects the store for a request and retains its routes for cross-board commands.
    pub async fn scoped_to_board(&self, board: &str) -> Result<Cow<'_, Store>> {
        if self.board_stores.is_none() {
            return Ok(Cow::Borrowed(self));
        }
        let mut scoped = self.for_board(board).await?.clone();
        scoped.board_stores.clone_from(&self.board_stores);
        Ok(Cow::Owned(scoped))
    }
}
