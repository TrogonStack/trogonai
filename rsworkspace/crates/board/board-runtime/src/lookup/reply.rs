use anyhow::{Result, ensure};
use board_domain::thread::{ThreadAction, ThreadCommand, ThreadError, ThreadEvent, ThreadState};
use trogon_decider_runtime::ExecutionResult;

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

type Outcome = ExecutionResult<ThreadState, ThreadEvent>;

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
        let (ThreadAction::Reply { id, .. }
        | ThreadAction::ImportSlackReply { id, .. }
        | ThreadAction::ImportConnectorReply { id, .. }) = &cmd.action
        else {
            anyhow::bail!("expected reply command");
        };
        board_id(board)?;
        thread_id(&cmd.thread_id)?;
        ensure!(crate::valid_id(id, "msg-"), "invalid reply id");
        Box::pin(execute(store, board, cmd, connector)).await
    }
}

/// Runs the reply through the shared decider runtime, pinned to the Thread subject revision it
/// observed. The command's idempotency key makes a retry settle as `AlreadyApplied`.
async fn execute(
    store: &Store,
    board: &str,
    cmd: &ThreadCommand,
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
    let (ThreadAction::Reply { id, .. } | ThreadAction::ImportSlackReply { id, .. }) = &cmd.action else {
        anyhow::bail!("expected reply command");
    };
    for _ in 0..crate::constants::THREAD_WRITE_ATTEMPTS {
        // A message id is unique across threads, which no one Thread subject decides. Reserve it
        // for this thread only once the decider would accept the reply, so a reply that fails its
        // own validation never holds the id.
        let seen = store.observe_thread(board, &cmd.thread_id).await?;
        if seen.state.decide(cmd).is_ok() {
            store
                .reserve_message_id(board, &cmd.thread_id, id, Some(cmd.fingerprint()?))
                .await?;
        }
        #[cfg(test)]
        if let Some(hook) = race_test_hook::get() {
            hook.hold(&cmd.thread_id).await;
        }
        // Pin the append to the observed revision and record the actor for claimant projections.
        match Box::pin(store.append_thread_recorded_with_ids(
            board,
            cmd,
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
