//! Reconstructing a screen from a durable session's checkpoint and journal.

use trogonai_harness_types::time::UnixMillis;

use crate::checkpoint::{ScreenRecovery, ScreenUnavailableReason};
use crate::cursor::RawCursor;
use crate::engine::checkpoint::InvalidEngineCheckpointError;
use crate::engine::{FeedError, FeedMode, Grid, InvalidGridSizeError, supports_checkpoint_revision};
use crate::store::checkpoint_file::contiguous_after_checkpoint;
use crate::store::durable_session::{DurableSession, StoreError, checkpoint_load_unavailable_reason};

use super::actions::MAX_READ_BYTES;

use crate::native_session::constants::INITIAL_CURSOR;

/// [`InvalidEngineCheckpointError`] is a closed, three-variant enum, so every remaining arm is
/// covered here and there is no fallback left to take.
pub(crate) const fn engine_checkpoint_unavailable_reason(err: InvalidEngineCheckpointError) -> ScreenUnavailableReason {
    match err {
        InvalidEngineCheckpointError::UnsupportedRevision(_) => ScreenUnavailableReason::UnsupportedSchema,
        InvalidEngineCheckpointError::TooLarge | InvalidEngineCheckpointError::Malformed => {
            ScreenUnavailableReason::Corrupt
        }
    }
}

/// This stays an exhaustive match rather than a bare `true` so a newly added variant fails to
/// compile here instead of silently defaulting to "corrupt".
pub(crate) const fn replay_feed_error_is_corrupt(err: FeedError) -> bool {
    match err {
        FeedError::SynchronizedUpdateTooLarge
        | FeedError::InvalidParserState
        | FeedError::TooManyCsiParameters
        | FeedError::TooManyCsiIntermediates
        | FeedError::ControlStringTooLarge
        | FeedError::ReplyEffectCapacityExceeded
        | FeedError::HyperlinkPoolCapacityExceeded
        | FeedError::CombiningPoolCapacityExceeded => true,
    }
}

/// Why [`replay_engine`] could not bring `grid` forward to `output`.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ReplayEngineError {
    /// The read itself failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Raw output required for replay is missing.
    #[error("the raw output between the replay cursor and the journal has a gap")]
    RawGap,
    /// The retained screen data is corrupt.
    #[error("the journal does not replay into a well-formed screen")]
    Corrupt,
}

/// Feeds `durable`'s journal into `grid`, from `start` up to `output`.
///
/// # Errors
///
/// [`ReplayEngineError::RawGap`] when a read lands on a gap or the journal
/// runs out before reaching `output`, [`ReplayEngineError::Corrupt`] when a
/// page does not line up with the cursor it was read at, feeds into a state
/// [`replay_feed_error_is_corrupt`] does not trust, or answers with a reply
/// nothing was there to receive, and [`ReplayEngineError::Store`] when the
/// read itself fails.
pub(crate) async fn replay_engine(
    durable: &mut DurableSession,
    grid: &mut Grid,
    start: RawCursor,
    output: RawCursor,
) -> Result<(), ReplayEngineError> {
    let mut cursor = start;
    while cursor < output {
        let page = durable.read(cursor, MAX_READ_BYTES).await?;
        if page.gap.is_some() {
            return Err(ReplayEngineError::RawGap);
        }
        let Some(range) = page.range else {
            return Err(ReplayEngineError::Corrupt);
        };
        if range.start() != cursor || range.end() <= cursor || range.end() > output {
            return Err(ReplayEngineError::Corrupt);
        }
        let result = grid.feed_mode(&page.output, FeedMode::JournalReplay).map_err(|err| {
            if replay_feed_error_is_corrupt(err) {
                ReplayEngineError::Corrupt
            } else {
                unreachable!(
                    "every FeedError variant is corrupt today; a new \
                         non-corrupt variant needs a matching \
                         ReplayEngineError arm here"
                )
            }
        })?;
        if !result.replies.is_empty() {
            return Err(ReplayEngineError::Corrupt);
        }
        cursor = range.end();
    }
    if cursor != output {
        return Err(ReplayEngineError::RawGap);
    }
    Ok(())
}

/// Why [`reconstruct_engine`] could not bring a durable session's screen
/// back.
#[derive(Debug, thiserror::Error)]
pub enum ReconstructEngineError {
    /// The read, the checkpoint load, or marking the screen unavailable
    /// itself failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The session's own recorded dimensions cannot back a grid.
    #[error(transparent)]
    InvalidGridSize(#[from] InvalidGridSizeError),
    /// No retained screen data is available.
    #[error("nothing was ever written down for this screen")]
    Missing,
    /// The retained screen data is corrupt.
    #[error("the journal does not replay into a well-formed screen")]
    Corrupt,
    /// The retained screen schema is unsupported.
    #[error("the saved screen was written by an engine this one cannot read")]
    UnsupportedSchema,
    /// Required screen data was evicted by retention.
    #[error("the saved screen has since been dropped to save room")]
    RetentionEvicted,
    /// Raw output required for replay is missing.
    #[error("the raw output between the replay cursor and the journal has a gap")]
    RawGap,
    /// A resize was not covered by a screen checkpoint.
    #[error("the terminal was resized and nothing has been written down since")]
    ResizeUncheckpointed,
}

impl From<ScreenUnavailableReason> for ReconstructEngineError {
    fn from(reason: ScreenUnavailableReason) -> Self {
        match reason {
            ScreenUnavailableReason::Missing => Self::Missing,
            ScreenUnavailableReason::Corrupt => Self::Corrupt,
            ScreenUnavailableReason::UnsupportedSchema => Self::UnsupportedSchema,
            ScreenUnavailableReason::RetentionEvicted => Self::RetentionEvicted,
            ScreenUnavailableReason::RawGap => Self::RawGap,
            ScreenUnavailableReason::ResizeUncheckpointed => Self::ResizeUncheckpointed,
        }
    }
}

/// Replays a durable session's journal from the very start, because no
/// usable checkpoint was found.
///
/// Called only from [`reconstruct_engine`], so it stays private to this module rather than
/// `pub(crate)` like its sibling.
async fn replay_from_start(
    durable: &mut DurableSession,
    initial: RawCursor,
    available: RawCursor,
    output: RawCursor,
    reason: ScreenUnavailableReason,
    now: UnixMillis,
) -> Result<Grid, ReconstructEngineError> {
    let unavailable_reason = if !durable.record().raw_replay_exact && reason == ScreenUnavailableReason::Missing {
        ScreenUnavailableReason::ResizeUncheckpointed
    } else {
        reason
    };

    if !durable.record().raw_replay_exact {
        durable.mark_screen_unavailable(unavailable_reason, now).await?;
        return Err(unavailable_reason.into());
    }

    if available != initial {
        let gap_reason = if reason == ScreenUnavailableReason::RetentionEvicted {
            ScreenUnavailableReason::RetentionEvicted
        } else {
            ScreenUnavailableReason::RawGap
        };
        durable.mark_screen_unavailable(gap_reason, now).await?;
        return Err(gap_reason.into());
    }

    let dimensions = durable.record().dimensions;
    let mut grid = Grid::new(dimensions.columns(), dimensions.rows())?;

    match replay_engine(durable, &mut grid, initial, output).await {
        Ok(()) => {}
        Err(ReplayEngineError::RawGap) => {
            durable
                .mark_screen_unavailable(ScreenUnavailableReason::RawGap, now)
                .await?;
            return Err(ReconstructEngineError::RawGap);
        }
        Err(ReplayEngineError::Corrupt) => {
            durable
                .mark_screen_unavailable(ScreenUnavailableReason::Corrupt, now)
                .await?;
            return Err(ReconstructEngineError::Corrupt);
        }
        Err(ReplayEngineError::Store(error)) => return Err(error.into()),
    }

    durable.mark_screen_unavailable(unavailable_reason, now).await?;
    Ok(grid)
}

/// Reconstructs a durable session's screen from its checkpoint, falling back
/// to a full replay when the checkpoint is missing, unusable, or does not
/// reach far enough.
///
/// # Errors
///
/// Whatever the durable session's own read, checkpoint load, or unavailable
/// mark fails with, [`InvalidGridSizeError`] when its recorded dimensions cannot
/// back a grid, and one of [`ReconstructEngineError`]'s named variants when
/// no usable screen could be brought back.
pub(crate) async fn reconstruct_engine(
    durable: &mut DurableSession,
    now: UnixMillis,
) -> Result<Grid, ReconstructEngineError> {
    let initial = INITIAL_CURSOR;
    let available = durable.available_cursor();
    let output = durable.output_cursor();
    let checkpoint_reason = match durable.record().screen_recovery {
        ScreenRecovery::Available(_) => ScreenUnavailableReason::Corrupt,
        ScreenRecovery::Unavailable(reason) => reason,
    };

    let checkpoint = match durable.load_checkpoint().await {
        Ok(Some(checkpoint)) => checkpoint,
        Ok(None) => {
            return replay_from_start(durable, initial, available, output, checkpoint_reason, now).await;
        }
        Err(error) => {
            let reason = checkpoint_load_unavailable_reason(&error).ok_or(ReconstructEngineError::Store(error))?;
            return replay_from_start(durable, initial, available, output, reason, now).await;
        }
    };

    if !supports_checkpoint_revision(checkpoint.envelope.engine_schema_revision().get()) {
        return replay_from_start(
            durable,
            initial,
            available,
            output,
            ScreenUnavailableReason::UnsupportedSchema,
            now,
        )
        .await;
    }

    // Not covered by a targeted test: driving `available_from` past a stored
    // checkpoint's `applied_cursor` needs store-internal access this module
    // does not have. Every public path that could move `available_cursor()`
    // forward (`begin_raw_gap`, `resize`) also drops or invalidates the
    // checkpoint that would otherwise still be contiguous, so there is no
    // way to reach this arm through `DurableSession`'s own API alone.
    if !contiguous_after_checkpoint(&checkpoint.envelope, available, output) {
        durable
            .mark_screen_unavailable(ScreenUnavailableReason::RawGap, now)
            .await?;
        return Err(ReconstructEngineError::RawGap);
    }

    let mut grid = match Grid::restore_checkpoint(&checkpoint.payload) {
        Ok(grid) => grid,
        Err(error) => {
            let reason = engine_checkpoint_unavailable_reason(error);
            return replay_from_start(durable, initial, available, output, reason, now).await;
        }
    };

    // Not covered by a targeted test either: `record().dimensions` only changes through
    // `resize`, and `resize` also invalidates whatever `Available` checkpoint would otherwise
    // have carried the old dimensions, so a restored checkpoint's grid and the record's current
    // dimensions have never been observed to disagree through public API alone.
    let dimensions = durable.record().dimensions;
    if grid.rows != dimensions.rows() || grid.cols != dimensions.columns() {
        return replay_from_start(
            durable,
            initial,
            available,
            output,
            ScreenUnavailableReason::Corrupt,
            now,
        )
        .await;
    }

    match replay_engine(durable, &mut grid, checkpoint.envelope.applied_cursor(), output).await {
        Ok(()) => Ok(grid),
        Err(ReplayEngineError::RawGap) => {
            durable
                .mark_screen_unavailable(ScreenUnavailableReason::RawGap, now)
                .await?;
            Err(ReconstructEngineError::RawGap)
        }
        Err(ReplayEngineError::Corrupt) => {
            durable
                .mark_screen_unavailable(ScreenUnavailableReason::Corrupt, now)
                .await?;
            Err(ReconstructEngineError::Corrupt)
        }
        Err(ReplayEngineError::Store(error)) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests;
