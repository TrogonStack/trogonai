//! The revision-checked record that binds a browser to a stored connection.
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) struct Link {
    pub(super) store: jetstream::kv::Store,
    pub(super) key: String,
    pub(super) revision: u64,
    pub(super) slot: usize,
    pub(super) browser_until: i64,
}

impl Link {
    pub fn is_plan(&self) -> bool {
        self.slot < 2
    }

    pub fn browser_expired(&self) -> bool {
        !now().is_ok_and(|current| self.browser_until > current)
    }

    pub async fn clear(self) -> Result<(), ()> {
        self.store
            .delete_expect_revision(self.key, Some(self.revision))
            .await
            .map_err(|_| ())
    }
}

pub(super) fn now() -> Result<i64, ()> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ())?
        .as_secs()
        .try_into()
        .map_err(|_| ())
}
