//! [`Session::screen_action`], the live half of a screen request.

use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_types::time::UnixMillis;

use crate::authority::AuthorityClaim;
use crate::engine::snapshot::InvalidRenderCellError;
use crate::lifecycle::Action;
use crate::result::ScreenResult;
use crate::store::durable_session::{OwnerCatalogVerifier, StoreError};

use super::super::replay::{ReconstructEngineError, reconstruct_engine};
use super::Session;

/// Why [`Session::screen_action`] could not answer.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ScreenActionError {
    /// The claim was not authorized.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The engine was not live, and the durable fallback could not bring the
    /// screen back.
    #[error(transparent)]
    Reconstruct(#[from] ReconstructEngineError),
    /// The grid could not be projected as a screen.
    #[error(transparent)]
    Render(#[from] InvalidRenderCellError),
}

impl Session {
    /// Answers a screen request against this session: the live engine when
    /// it is available, a durable reconstruction of it otherwise.
    ///
    /// # Errors
    ///
    /// A [`StoreError`] when `claim` is not authorized for
    /// [`Action::Screen`], a [`ReconstructEngineError`] when the engine is
    /// not live and the durable fallback cannot rebuild it, or an
    /// [`InvalidRenderCellError`] when the grid cannot be projected as a screen.
    pub(crate) async fn screen_action(
        &mut self,
        claim: &AuthorityClaim,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        now: UnixMillis,
    ) -> Result<ScreenResult, ScreenActionError> {
        let authorization = self
            .durable
            .authorize(claim, Action::Screen, catalog, processes, now)
            .await?;
        let snapshot = if self.screen_available {
            self.engine.render_snapshot()?
        } else {
            let grid = reconstruct_engine(&mut self.durable, now).await?;
            grid.render_snapshot()?
        };
        let facts = self.facts_locked(&authorization);
        Ok(ScreenResult {
            session: facts,
            snapshot,
        })
    }
}

#[cfg(test)]
mod tests;
