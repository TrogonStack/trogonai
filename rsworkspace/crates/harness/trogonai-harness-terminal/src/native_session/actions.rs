//! Turning a validated read or screen request into a durable session's
//! answer, and mapping a launch failure to the code a client sees.
//!
//! `screenDurable`'s own caller, `SupportedRegistry.screen`, resolves the
//! authorization and calls `reconstructEngine` through this crate's
//! `native_session::replay`; `screen_durable` here does the same, taking an
//! already-resolved [`Authorization`] rather than a claim to distinguish it
//! from [`read_action`], which resolves its own.

use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_types::time::UnixMillis;

use crate::authority::AuthorityClaim;
use crate::cursor::RawCursor;
use crate::engine::snapshot::InvalidRenderCellError;
use crate::lifecycle::Action;
use crate::result::{InvalidReadResultError, ReadResult, ScreenResult, StructuredErrorCode};
use crate::store::durable_session::{DurableSession, OwnerCatalogVerifier, StoreError};
use crate::store::proof::Authorization;
use crate::tmux_session::{TmuxIncompatibleError, TmuxUnavailableError, WriteLauncherConfigError};

use super::facts::projected_facts;
use super::replay::{ReconstructEngineError, reconstruct_engine};

pub(crate) use crate::native_session::constants::MAX_READ_BYTES;

/// Why [`read_action`] could not answer.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ReadActionError {
    /// The claim was not authorized, or the read itself failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The assembled result did not hold together.
    #[error(transparent)]
    Result(#[from] InvalidReadResultError),
}

/// Reads what a session has written, if `claim` is authorized to.
///
/// # Errors
///
/// A [`StoreError`] when `claim` is not authorized for [`Action::Read`] or the
/// read itself fails, or an [`InvalidReadResultError`] when the assembled result
/// does not hold together.
pub(crate) async fn read_action(
    durable: &mut DurableSession,
    cursor: RawCursor,
    claim: &AuthorityClaim,
    catalog: &dyn OwnerCatalogVerifier,
    processes: &dyn BackgroundProcesses,
    now: UnixMillis,
) -> Result<ReadResult, ReadActionError> {
    let authorization = durable.authorize(claim, Action::Read, catalog, processes, now).await?;
    let read = durable.read(cursor, MAX_READ_BYTES).await;
    durable.release_completed_handles();
    let page = read?;
    let facts = projected_facts(durable.facts(), &authorization);
    Ok(ReadResult::new(facts, page.output, page.range)?)
}

/// Why [`screen_durable`] could not answer.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ScreenDurableError {
    /// [`super::replay::reconstruct_engine`] could not bring the screen back.
    #[error(transparent)]
    Reconstruct(#[from] ReconstructEngineError),
    /// The reconstructed grid could not be projected as a screen.
    #[error(transparent)]
    Render(#[from] InvalidRenderCellError),
}

/// Reconstructs and returns a durable session's screen, for a caller that
/// already resolved `authorization` itself.
///
/// That caller is the live session registry and is out of this slice's scope for the same
/// reason `screenAction` is.
///
/// # Errors
///
/// Whatever [`super::replay::reconstruct_engine`] could not bring the screen
/// back with, or an [`InvalidRenderCellError`] when the reconstructed grid could
/// not be projected as a screen.
pub(crate) async fn screen_durable(
    durable: &mut DurableSession,
    authorization: &Authorization,
    now: UnixMillis,
) -> Result<ScreenResult, ScreenDurableError> {
    let grid = reconstruct_engine(durable, now).await?;
    let snapshot = grid.render_snapshot()?;
    let facts = projected_facts(durable.facts(), authorization);
    Ok(ScreenResult {
        session: facts,
        snapshot,
    })
}

/// The code a launch failure should be reported to a client as.
///
/// Several reference arms have no Rust carrier to convert from yet:
///
/// The `From` impl waits on that re-export, not on a port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LaunchFailureCode(StructuredErrorCode);

impl LaunchFailureCode {
    /// The [`StructuredErrorCode`] this failure should be reported as.
    pub(crate) fn code(self) -> StructuredErrorCode {
        self.0
    }
}

/// `error.TmuxUnavailableError => .pty_unavailable` in `launchFailureCode`.
impl From<TmuxUnavailableError> for LaunchFailureCode {
    fn from(_: TmuxUnavailableError) -> Self {
        Self(StructuredErrorCode::PtyUnavailable)
    }
}

/// `error.TmuxIncompatibleError => .protocol_incompatible` in `launchFailureCode`.
impl From<TmuxIncompatibleError> for LaunchFailureCode {
    fn from(_: TmuxIncompatibleError) -> Self {
        Self(StructuredErrorCode::ProtocolIncompatible)
    }
}

impl From<WriteLauncherConfigError> for LaunchFailureCode {
    fn from(error: WriteLauncherConfigError) -> Self {
        match error {
            WriteLauncherConfigError::TooLarge(_) => Self(StructuredErrorCode::InvalidRequest),
            WriteLauncherConfigError::Write(_) => Self(StructuredErrorCode::StartupFailed),
        }
    }
}

#[cfg(test)]
mod tests;
