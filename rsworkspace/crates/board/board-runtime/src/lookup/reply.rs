use anyhow::{Context, Result, ensure};
use async_nats::jetstream::kv;
use board_domain::thread::{ThreadAction, ThreadCommand, ThreadError, ThreadEvent, ThreadState};
use serde::Deserialize;
use trogon_decider::Events;
use trogon_decider_nats::{StreamSubject, subject_current_position};
use trogon_decider_runtime::{ExecutionResult, ReadFrom, ReadStreamRequest, StreamPosition, StreamRead};

use super::{Lookups, bucket, component, posted};
use crate::{
    Family, Store,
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
    ids: ConnectorWriteIds<'a>,
}

#[derive(Clone, Eq, PartialEq, Deserialize)]
struct InboxIntent {
    id: String,
    key: String,
    channel: String,
    thread: String,
}

impl ConnectorGuard<'_> {
    fn intent(self) -> Option<InboxIntent> {
        let event = self.intake?.event();
        Some(InboxIntent {
            id: event.id.clone(),
            key: event.key.clone(),
            channel: event.channel.clone(),
            thread: event.thread.clone(),
        })
    }
}

#[derive(Deserialize)]
enum Claim {
    Vacant,
    Pending {
        expected: StreamPosition,
        command: Box<ThreadCommand>,
        #[serde(default)]
        intake: Option<InboxIntent>,
    },
    Committed {
        thread: String,
    },
}

/// Removes a drained legacy claim. When another writer changed it first the caller reads it again.
async fn release(bucket: &kv::Store, key: &str, revision: u64) -> Result<()> {
    match bucket.delete_expect_revision(key, Some(revision)).await {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == kv::DeleteErrorKind::WrongLastRevision => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// Records `thread` as the owner of `id` in its reservation subject. A reservation that already
/// names another thread is the authority, so the drained claim adds nothing to it.
async fn adopt(store: &Store, board: &str, thread: &str, id: &str, fingerprint: Option<[u8; 32]>) -> Result<()> {
    match store.reserve_message_id(board, thread, id, fingerprint).await {
        Err(error) if matches!(error.downcast_ref::<ThreadError>(), Some(ThreadError::MessageExists)) => Ok(()),
        other => other,
    }
}

impl Lookups {
    /// Replies run through the Thread decider; the command's idempotency key settles a retry.
    /// Write-ahead claims an older release left in `board-message-claims` are drained here: each is
    /// finished or released, then deleted, and no new claim is ever written.
    pub(crate) async fn reply(store: &Store, board: &str, cmd: &ThreadCommand) -> Result<Outcome> {
        Box::pin(Self::reply_guarded(store, board, cmd, None)).await
    }

    pub(crate) async fn connector_reply(
        store: &Store,
        board: &str,
        caller: &Caller,
        cmd: &ThreadCommand,
        intake: Option<&ConnectorIntake>,
        ids: ConnectorWriteIds<'_>,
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
        let home = store.issue_storage_home(board, &cmd.thread_id).await?;
        let key = format!("{home}.{}", component(id));
        let claims = Box::pin(bucket(&store.js, "board-message-claims")).await?;
        loop {
            let entry = claims.entry(&key).await?;
            let revision = entry.as_ref().map_or(0, |entry| entry.revision);
            let claim: Claim = match entry {
                Some(entry) if entry.operation == kv::Operation::Put => serde_json::from_slice(&entry.value)?,
                _ => Claim::Vacant,
            };
            match claim {
                Claim::Committed { thread } => {
                    // The claim named the thread that owns the id. Its reservation subject records
                    // that from now on, so the claim can go.
                    adopt(store, board, &thread, id, None).await?;
                    release(&claims, &key, revision).await?;
                }
                Claim::Pending {
                    expected,
                    command,
                    intake,
                } => {
                    ensure!(
                        intake.is_none() || connector.and_then(ConnectorGuard::intent) == intake,
                        AccessError::Denied
                    );
                    let result = Box::pin(finish(
                        store,
                        board,
                        (&claims, &key, revision),
                        &command,
                        expected,
                        id,
                        connector,
                    ))
                    .await;
                    if command.as_ref() == cmd {
                        return result;
                    }
                    if let Err(error) = result
                        && claims
                            .entry(&key)
                            .await?
                            .is_some_and(|entry| entry.revision == revision)
                    {
                        return Err(error);
                    }
                }
                Claim::Vacant => {
                    return Box::pin(execute(store, board, cmd, None, connector)).await;
                }
            }
        }
    }
}

async fn finish(
    store: &Store,
    board: &str,
    claim: (&kv::Store, &str, u64),
    cmd: &ThreadCommand,
    expected: StreamPosition,
    id: &str,
    connector: Option<ConnectorGuard<'_>>,
) -> Result<Outcome> {
    if matches!(cmd.action, ThreadAction::ImportConnectorReply { .. }) {
        let guard = connector.ok_or(AccessError::Denied)?;
        let caller = guard.caller;
        ensure!(caller.authored_message(&cmd.actor), AccessError::Denied);
        if let Some(intake) = guard.intake {
            store
                .verify_connector_intake_command(board, caller, intake, cmd)
                .await?;
        }
    }
    let (claims, key, revision) = claim;
    let result = match Box::pin(execute(store, board, cmd, Some(expected), connector)).await {
        Ok(written) => Ok(written),
        Err(error) if matches!(error.downcast_ref::<ThreadError>(), Some(ThreadError::MessageExists)) => Err(error),
        Err(error) => {
            let (home, _) = key.split_once('.').context("invalid message claim key")?;
            let subject = StreamSubject::new(format!("trogonai.board.v1.events.{home}.thread.{}", cmd.thread_id))?;
            let actual = subject_current_position(store.stream(), &subject).await?;
            if actual == Some(expected) {
                return Err(error);
            }
            // Once the subject revision changes an old helper can no longer append under this claim.
            landed_reply(store, board, home, cmd, expected, id).await?.ok_or(error)
        }
    };
    if result.is_ok() {
        adopt(store, board, &cmd.thread_id, id, Some(cmd.fingerprint()?)).await?;
    }
    // Finished or released, the claim is drained either way.
    release(claims, key, revision).await?;
    result
}

/// Looks for the reply a lost acknowledgement may have left behind after the claim's recorded revision.
async fn landed_reply(
    store: &Store,
    board: &str,
    home: &str,
    cmd: &ThreadCommand,
    expected: StreamPosition,
    id: &str,
) -> Result<Option<Outcome>> {
    let owner = store
        .logical_content_board(home, &cmd.thread_id)
        .await?
        .ok_or(board_domain::issue::IssueError::Missing)?;
    let adapter = store.aggregate(&owner, Family::Thread)?;
    let history = adapter
        .read_stream(ReadStreamRequest {
            stream_id: cmd.thread_id.as_str(),
            from: ReadFrom::after(expected)?,
        })
        .await?;
    for record in history.events {
        if crate::issues::deletion::is_issue_fence(&record.event.r#type) {
            continue;
        }
        let event = record
            .decode::<ThreadEvent>()?
            .into_decoded()
            .context("unknown thread event")?;
        if event.message.id == id && posted(&event) {
            let fingerprint = cmd.fingerprint()?;
            if let Some(key) = &cmd.idempotency_key {
                ensure!(
                    event.actor == cmd.actor
                        && event.receipt().is_some_and(|receipt| receipt.key == *key
                            && receipt.fingerprint.as_slice() == fingerprint
                            && receipt
                                .actor_is_workload
                                .is_none_or(|kind| kind == cmd.actor_is_workload)),
                    ThreadError::MessageExists
                );
            }
            return Ok(Some(Outcome {
                stream_position: record.stream_position,
                events: Events::one(event),
                state: Box::pin(store.thread_state(board, &cmd.thread_id)).await?,
            }));
        }
    }
    Ok(None)
}

/// Runs the reply through the shared decider runtime, pinned to the Thread subject revision it
/// observed. The command's idempotency key makes a retry settle as `AlreadyApplied`; `expected`
/// pins a drained legacy claim to the revision it recorded instead.
async fn execute(
    store: &Store,
    board: &str,
    cmd: &ThreadCommand,
    expected: Option<StreamPosition>,
    connector: Option<ConnectorGuard<'_>>,
) -> Result<Outcome> {
    if matches!(cmd.action, ThreadAction::ImportConnectorReply { .. }) {
        return Box::pin(store.append_connector_import_scoped(
            board,
            connector.ok_or(AccessError::Denied)?.caller,
            cmd,
            expected,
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
        // own validation never holds the id. A drained claim's append is pinned to a revision that
        // may be stale, so it reserves only after `finish` proves the reply landed.
        let seen = store.observe_thread(board, &cmd.thread_id).await?;
        if expected.is_none() && seen.state.decide(cmd).is_ok() {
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
            expected.or(seen.position),
            Some(&cmd.actor),
            connector.map_or_else(ConnectorWriteIds::default, |guard| guard.ids),
        ))
        .await
        {
            // An unpinned write lost a race: the decider decides again against the newer revision.
            Err(error) if expected.is_none() && is_revision_conflict(&error) => {}
            other => return other,
        }
    }
    Err(ThreadError::ReplyConflict.into())
}
