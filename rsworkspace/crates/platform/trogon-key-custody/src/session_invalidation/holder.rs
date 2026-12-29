use super::{SessionInvalidationDenied, SessionInvalidationReceiver};
use trogon_sealing::{InvalidationWatermark, SeriesId};

/// A client bound to one healthy interval of a single series watch.
/// After a disconnect, bind a fresh holder only once catch-up completes.
#[derive(Clone, Debug)]
pub struct SessionHolderWatermark {
    watch: SessionInvalidationReceiver,
    generation: u64,
}

impl SessionInvalidationReceiver {
    pub fn holder(&self) -> Result<SessionHolderWatermark, SessionInvalidationDenied> {
        let generation = self.require_ready()?.health_generation();
        Ok(SessionHolderWatermark {
            watch: self.clone(),
            generation,
        })
    }
}

impl InvalidationWatermark for SessionHolderWatermark {
    fn applied_revision(&self, series: &SeriesId) -> Option<u64> {
        let ready = self.watch.require_ready().ok()?;
        (self.watch.series() == series && ready.health_generation() == self.generation).then_some(ready.applied())
    }
}

#[cfg(test)]
mod tests;
