use anyhow::{Context, Result, ensure};
use board_domain::thread::{ThreadAction, ThreadCommand, ThreadError, ThreadEvent, ThreadState, ThreadWrite};
use trogon_decider_runtime::CommandSuccess;

use super::Lookups;
use crate::{
    Store,
    access::{AccessError, Caller},
    board_id,
    connector_admission::ConnectorIntake,
    connector_write::ConnectorWriteIds,
    thread_id,
    thread_revision::is_revision_conflict,
};

#[cfg(test)]
pub(crate) mod race_test_hook;

type Outcome = CommandSuccess<ThreadState, ThreadEvent>;

#[derive(Clone, Copy)]
struct ConnectorGuard<'a> {
    caller: &'a Caller,
    intake: Option<&'a ConnectorIntake>,
    ids: ConnectorWriteIds,
}

impl Lookups {
    /// Replies run through the Thread decider; the command's idempotency key settles a retry.
    pub(crate) async fn reply(store: &Store, board: &str, cmd: &ThreadCommand) -> Result<Outcome> {
        Box::pin(Self::reply_guarded(store, board, cmd, None)).await
    }

    pub(crate) async fn connector_reply(
        store: &Store,
        board: &str,
        caller: &Caller,
        cmd: &ThreadCommand,
        intake: Option<&ConnectorIntake>,
        ids: ConnectorWriteIds,
    ) -> Result<Outcome> {
        Box::pin(Self::reply_guarded(
            store,
            board,
            cmd,
            Some(ConnectorGuard { caller, intake, ids }),
        ))
        .await
    }

    async fn reply_guarded(
        store: &Store,
        board: &str,
        cmd: &ThreadCommand,
        connector: Option<ConnectorGuard<'_>>,
    ) -> Result<Outcome> {
        let id = crate::requests::reply_id(&cmd.action).context("expected reply command")?;
        board_id(board)?;
        thread_id(&cmd.thread_id)?;
        ensure!(crate::valid_reply_id(id), "invalid reply id");
        Box::pin(execute(store, board, cmd, id, connector)).await
    }
}

/// Runs the reply through the shared decider runtime, pinned to the Thread subject revision it
/// observed. The command's idempotency key makes a retry settle as `AlreadyApplied`.
async fn execute(
    store: &Store,
    board: &str,
    cmd: &ThreadCommand,
    id: &str,
    connector: Option<ConnectorGuard<'_>>,
) -> Result<Outcome> {
    if matches!(cmd.action, ThreadAction::ImportConnectorReply { .. }) {
        return Box::pin(store.append_connector_import_scoped(
            board,
            connector.ok_or(AccessError::Denied)?.caller,
            cmd,
            None,
            connector.and_then(|guard| guard.intake),
            connector.map_or_else(ConnectorWriteIds::default, |guard| guard.ids),
        ))
        .await;
    }
    let write = ThreadWrite::new(cmd, store.live_run_details)?;
    let mut completion = matches!(cmd.action, ThreadAction::Task { .. }).then(|| cmd.clone());
    for _ in 0..crate::constants::THREAD_WRITE_ATTEMPTS {
        // A message id is unique across threads, which no one Thread subject decides. Reserve it
        // for this thread only once the decider would accept the reply, so a reply that fails its
        // own validation never holds the id.
        let seen = store.observe_thread(board, &cmd.thread_id).await?;
        if seen.state.decide(&write).is_ok() {
            store
                .reserve_message_id(board, &cmd.thread_id, id, Some(write.fingerprint()?))
                .await?;
        }
        #[cfg(test)]
        if let Some(hook) = race_test_hook::get() {
            hook.hold(&cmd.thread_id).await;
        }
        // The request binding and reservation may have outlived the lease.
        // Check it again at each attempt against the pinned thread revision.
        if let Some(command) = &mut completion
            && let ThreadAction::Task { now_ms, .. } = &mut command.action
        {
            *now_ms = crate::clock::clock_ms()?;
        }
        // Pin the append to the observed revision and record the actor for claimant projections.
        match Box::pin(store.append_thread_recorded_with_ids(
            board,
            completion.as_ref().unwrap_or(cmd),
            seen.position,
            Some(&cmd.actor),
            connector.map_or_else(ConnectorWriteIds::default, |guard| guard.ids),
        ))
        .await
        {
            // An unpinned write lost a race: the decider decides again against the newer revision.
            Err(error) if is_revision_conflict(&error) => {}
            other => return other,
        }
    }
    Err(ThreadError::ReplyConflict.into())
}
