use super::{GraphIntent, TaskQueue};
use anyhow::{Context, Result};
use async_nats::jetstream::{kv, stream::RawMessageErrorKind};
use board_domain::thread::{ThreadEvent, ThreadState};
use trogon_decider::{EventData, EventDecode, Events, Evolve};
use trogon_decider_nats::{TROGON_EVENT_TYPE, subject_current_position};
use trogon_decider_runtime::{ExecutionResult, StreamPosition};

#[derive(Debug, thiserror::Error)]
#[error("cannot decode legacy graph intent {key} at KV revision {revision}")]
pub struct LegacyGraphIntentDecodeError {
    pub key: String,
    pub revision: u64,
    #[source]
    source: serde_json::Error,
}

impl TaskQueue<'_> {
    pub(super) async fn drain_legacy_graph(&self, board: &str) -> Result<()> {
        let key = format!("graph.{board}");
        loop {
            let Some(entry) = self
                .needs
                .entry(&key)
                .await?
                .filter(|e| e.operation == kv::Operation::Put)
            else {
                return Ok(());
            };
            let revision = entry.revision;
            let intent: Option<GraphIntent> =
                serde_json::from_slice(&entry.value).map_err(|source| LegacyGraphIntentDecodeError {
                    key: key.clone(),
                    revision,
                    source,
                })?;
            if let Some(intent) = intent
                && let Err(error) = self.store.append_thread(board, &intent.command, intent.expected).await
            {
                let subject = self.subject(board, &intent.command.thread_id).await?;
                let position = subject_current_position(self.store.stream(), &subject).await?;
                if position <= intent.expected {
                    return Err(error);
                }
                // Once the head has moved the frozen append cannot land. Check its receipt
                // before retiring either an acknowledged effect or an obsolete intent.
                self.recovered_graph_result(board, &intent).await?;
            }
            match self.needs.delete_expect_revision(&key, Some(revision)).await {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == kv::DeleteErrorKind::WrongLastRevision => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }
    pub(super) async fn recovered_graph_result(
        &self,
        board: &str,
        intent: &GraphIntent,
    ) -> Result<Option<ExecutionResult<ThreadState, ThreadEvent>>> {
        let subject = self.subject(board, &intent.command.thread_id).await?;
        let Some(last) = subject_current_position(self.store.stream(), &subject).await? else {
            return Ok(None);
        };
        let mut from = 1;
        let mut state = ThreadState::default();
        let mut batch = Vec::new();
        let fingerprint = intent.command.fingerprint()?;
        let expected = intent.expected.map_or(0, |p| p.as_u64());
        loop {
            if from > last.as_u64() {
                return Ok(None);
            }
            let raw = match self
                .store
                .stream()
                .raw_message_builder()
                .sequence(from)
                .next_by_subject(subject.as_str())
                .send()
                .await
            {
                Ok(raw) => raw,
                Err(err) if err.kind() == RawMessageErrorKind::NoMessageFound => return Ok(None),
                Err(err) => return Err(err.into()),
            };
            let kind = raw
                .headers
                .get(TROGON_EVENT_TYPE)
                .context("missing graph event type")?
                .as_str();
            if crate::issues::deletion::is_issue_fence(kind) {
                from = raw
                    .sequence
                    .checked_add(1)
                    .context("exhausted transfer fence sequence")?;
                continue;
            }
            let event = ThreadEvent::decode(EventData::new(kind, &raw.payload))?
                .into_decoded()
                .context("unknown graph event")?;
            state = state.evolve(&event)?;
            if raw.sequence > expected {
                let found = event.actor == intent.command.actor
                    && event.receipt().is_some_and(|r| {
                        Some(&r.key) == intent.command.idempotency_key.as_ref()
                            && r.fingerprint.as_slice() == fingerprint
                    });
                batch.push(event);
                if found {
                    return Ok(Some(ExecutionResult {
                        stream_position: StreamPosition::try_new(raw.sequence)?,
                        events: Events::from_vec(batch).context("missing graph command events")?,
                        state,
                    }));
                }
                if batch.last().is_some_and(|e| e.receipt().is_some()) {
                    return Ok(None);
                }
            }
            from = raw.sequence.checked_add(1).context("exhausted stream sequence")?;
        }
    }
}
