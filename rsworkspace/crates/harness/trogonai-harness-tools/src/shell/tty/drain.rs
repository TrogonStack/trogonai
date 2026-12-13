//! Reading a TTY session's output while a wait on it runs.
//!
//! A session's journal holds at most its payload limit. Past that limit it drops the oldest
//! segments a checkpoint already covers, whether or not anybody has read them. If a wait only
//! reads once it ends, it loses whatever was dropped in the meantime. So a wait is cut into
//! slices, and the output so far is read into the registry between slices. The call still
//! returns when the whole wait would have. A burst larger than the journal limit within one
//! slice is still dropped, and the observation reports it as incomplete output.

use trogonai_harness_tooling::managed_execution::SnapshotState;

use super::super::call_types::ShellCallError;

/// The longest one slice of a TTY wait runs before the output so far is read.
pub(super) const DRAIN_INTERVAL_MS: u32 = 1_000;

/// A wait that can be cut into slices, with the output read between them.
pub(super) trait SlicedWait {
    /// Waits up to `ceiling_ms` for the session to exit, and says what it is now.
    async fn wait(&mut self, ceiling_ms: u32) -> Result<SnapshotState, ShellCallError>;

    /// Reads what the session has written so far, so the journal cannot drop it unread.
    async fn drain(&mut self, state: SnapshotState) -> Result<(), ShellCallError>;
}

/// Waits up to `ceiling_ms` in slices, reading output between them.
pub(super) async fn wait_sliced(
    target: &mut impl SlicedWait,
    ceiling_ms: u32,
) -> Result<SnapshotState, ShellCallError> {
    let state = target.wait(first_slice_ms(ceiling_ms)).await?;
    finish_wait(target, state, ceiling_ms).await
}

/// The first slice of a wait of `ceiling_ms`.
pub(super) fn first_slice_ms(ceiling_ms: u32) -> u32 {
    ceiling_ms.min(DRAIN_INTERVAL_MS)
}

/// Waits out the rest of a wait of `ceiling_ms` whose first slice ended with `state`.
pub(super) async fn finish_wait(
    target: &mut impl SlicedWait,
    mut state: SnapshotState,
    ceiling_ms: u32,
) -> Result<SnapshotState, ShellCallError> {
    let mut left_ms = ceiling_ms - first_slice_ms(ceiling_ms);
    while state == SnapshotState::Running && left_ms != 0 {
        target.drain(state).await?;
        let slice = left_ms.min(DRAIN_INTERVAL_MS);
        state = target.wait(slice).await?;
        left_ms -= slice;
    }
    Ok(state)
}

#[cfg(test)]
mod tests;
