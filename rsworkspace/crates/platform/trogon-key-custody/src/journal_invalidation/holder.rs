use trogon_sealing::{InvalidationWatermark, SeriesId};

use super::watch::JournalInvalidationReceiver;
use crate::session_invalidation::{SessionHolderWatermark, SessionInvalidationDenied};

/// A client bound to one healthy interval of a single journal series watch.
/// After a disconnect, bind a fresh holder only once catch-up completes.
#[derive(Clone, Debug)]
pub struct JournalHolderWatermark {
    inner: SessionHolderWatermark,
}

impl JournalInvalidationReceiver {
    pub fn holder(&self) -> Result<JournalHolderWatermark, SessionInvalidationDenied> {
        Ok(JournalHolderWatermark {
            inner: self.inner.holder()?,
        })
    }
}

impl InvalidationWatermark for JournalHolderWatermark {
    fn applied_revision(&self, series: &SeriesId) -> Option<u64> {
        self.inner.applied_revision(series)
    }
}

#[cfg(test)]
mod tests;
