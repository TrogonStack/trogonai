use anyhow::{Context, Result, ensure};
use async_nats::jetstream::kv;
use board_domain::thread::{ThreadAction, ThreadCommand, ThreadError, ThreadEvent, ThreadState};
use serde::{Deserialize, Serialize};
use trogon_decider::Events;
use trogon_decider_nats::{StreamSubject, subject_current_position};
use trogon_decider_runtime::{ExecutionResult, ReadFrom, ReadStreamRequest, StreamPosition, StreamRead};

use super::{Lookups, bucket, component, posted};
use crate::{
    Family, Store,
    access::{AccessError, Caller},
    board_id,
    connector_admission::ConnectorIntake,
    thread_id,
    thread_revision::is_revision_conflict,
};

type Outcome = ExecutionResult<ThreadState, ThreadEvent>;

#[derive(Clone, Copy)]
struct ConnectorGuard<'a> {
    caller: &'a Caller,
    intake: Option<&'a ConnectorIntake>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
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

#[derive(Serialize, Deserialize)]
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

async fn update(bucket: &kv::Store, key: &str, revision: u64, claim: &Claim) -> Result<Option<u64>> {
    match bucket.update(key, serde_json::to_vec(claim)?.into(), revision).await {
        Ok(rev) => Ok(Some(rev)),
        Err(err) if err.kind() == kv::UpdateErrorKind::WrongLastRevision => Ok(None),
        Err(err) => Err(err.into()),
    }
}

impl Lookups {
    /// The intent and stream revision let another writer safely finish a reply after a lost acknowledgement.
    pub(crate) async fn reply(store: &Store, board: &str, cmd: &ThreadCommand) -> Result<Outcome> {
        Box::pin(Self::reply_guarded(store, board, cmd, None)).await
    }

    pub(crate) async fn connector_reply(
        store: &Store,
        board: &str,
        caller: &Caller,
        cmd: &ThreadCommand,
        intake: Option<&ConnectorIntake>,
    ) -> Result<Outcome> {
        Box::pin(Self::reply_guarded(
            store,
            board,
            cmd,
            Some(ConnectorGuard { caller, intake }),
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
                    ensure!(thread == cmd.thread_id, "message id belongs to another thread");
                    ensure_not_posted_elsewhere(store, board, cmd, id).await?;
                    return Box::pin(execute(store, board, cmd, None, connector)).await;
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
                    ensure_not_posted_elsewhere(store, board, cmd, id).await?;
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
    let next = if result.is_ok() {
        Claim::Committed {
            thread: cmd.thread_id.clone(),
        }
    } else {
        Claim::Vacant
    };
    update(claims, key, revision, &next).await?;
    result
}

/// Rejects an explicit message id already posted by another thread.
///
/// The decider owns same-thread uniqueness and idempotent retries. A message id is unique across
/// threads, which no single Thread subject can decide, so this reads the rebuildable message index as
/// a pre-check only. Two first writes of one id to two threads racing past it are not closed here;
/// closing that needs a decider-owned uniqueness subject.
async fn ensure_not_posted_elsewhere(store: &Store, board: &str, cmd: &ThreadCommand, id: &str) -> Result<()> {
    let index = Box::pin(Lookups::open(store)).await?;
    let homes = index.message_homes(board).await?;
    if let Some((_, prior)) = index.posted_message(board, &homes, id).await? {
        ensure!(prior.thread_id == cmd.thread_id, ThreadError::MessageExists);
    }
    Ok(())
}

/// Looks for the reply a lost acknowledgement may have left behind, without folding the stream.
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
            from: ReadFrom::Beginning,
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
        if record.stream_position > expected && event.message.id == id && posted(&event) {
            return Ok(Some(Outcome {
                stream_position: record.stream_position,
                events: Events::one(event),
                state: Box::pin(store.thread_state(board, &cmd.thread_id)).await?,
            }));
        }
    }
    Ok(None)
}

/// Runs the reply through the shared decider runtime. The command's idempotency key makes a retry
/// settle as `AlreadyApplied`; `expected` pins a drained legacy claim to the revision it recorded.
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
        ))
        .await;
    }
    for _ in 0..16 {
        match Box::pin(store.append_thread(board, cmd, expected)).await {
            // An unpinned write lost a race: the decider decides again against the newer revision.
            Err(error) if expected.is_none() && is_revision_conflict(&error) => {}
            other => return other,
        }
    }
    Err(ThreadError::ReplyConflict.into())
}
