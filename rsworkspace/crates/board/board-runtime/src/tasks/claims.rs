use std::time::Duration;

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::{
    task_claim::{ClaimError, OpenTaskClaim, TaskClaimCommand, TaskClaimState},
    thread::{ThreadAction, ThreadCommand, ThreadError, ThreadWrite},
};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use trogon_decider::{EventData, EventDecode, Evolve};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_decider_runtime::{CommandError, DeciderRuntime, DecisionError, Headers, Native};
use trogonai_board_coordination_proto::tasks::v1::{self, __buffa::oneof::task_claim_event::Event};

use super::{ClaimNext, Claimant, TaskQueue, clock_ms};
use crate::{Family, board_id, thread_revision::is_revision_conflict};

/// Outcome of a claim retention pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClaimRetention {
    /// Won claim subjects older than the retention window that were purged.
    pub purged: u64,
    /// Claim subjects kept because they are open, pinned, or won too recently.
    pub retained: u64,
}

struct ClaimHistory {
    state: TaskClaimState,
    last_sequence: u64,
    last_time_ms: Option<i128>,
}

fn claim_subject(board: &str, id: &str) -> String {
    format!("trogonai.board.v1.events.{board}.task_claim.{id}")
}

pub(crate) fn claim_id(req: &ClaimNext) -> Result<String> {
    let mut hash = Sha256::new();
    for part in ["task-claim.v1", &req.actor, &req.idempotency_key] {
        hash.update(u32::try_from(part.len())?.to_be_bytes());
        hash.update(part.as_bytes());
    }
    Ok(hex::encode(hash.finalize()))
}

pub(super) fn opening(req: &ClaimNext) -> v1::ClaimOpened {
    v1::ClaimOpened {
        actor: req.actor.clone(),
        key: req.idempotency_key.clone(),
        channel: req.channel.clone(),
        labels: req.labels.clone().into_iter().collect(),
        lease_ms: req.lease_ms,
        wait_ms: req.wait_ms,
    }
}

fn grant(req: &ClaimNext, pin: &v1::ClaimPinned, claimant: &Claimant) -> ThreadCommand {
    ThreadCommand {
        thread_id: pin.thread.clone(),
        actor: req.actor.clone(),
        actor_profile: claimant.profile.clone(),
        actor_is_workload: claimant.is_workload,
        can_write_locked: claimant.can_write_locked,
        idempotency_key: Some(format!("board.claim-next.{}", req.idempotency_key)),
        action: ThreadAction::ClaimReady {
            if_revision: pin.root_revision,
            lease_ms: req.lease_ms,
            now_ms: pin.now_ms,
        },
    }
}

pub(super) enum Opening {
    Existing,
    FirstPin(v1::ClaimPinned),
}

impl TaskQueue<'_> {
    pub(super) async fn claim_state(&self, board: &str, id: &str) -> Result<(TaskClaimState, u64)> {
        let history = self.claim_history(board, id).await?;
        Ok((history.state, history.last_sequence))
    }

    async fn claim_history(&self, board: &str, id: &str) -> Result<ClaimHistory> {
        let subject = claim_subject(board, id);
        let mut next = 1;
        let mut state = TaskClaimState::Empty;
        let mut last_time_ms = None;
        loop {
            let raw = match self
                .store
                .stream()
                .raw_message_builder()
                .sequence(next)
                .next_by_subject(subject.as_str())
                .send()
                .await
            {
                Ok(raw) => raw,
                Err(e) if e.kind() == RawMessageErrorKind::NoMessageFound => {
                    return Ok(ClaimHistory {
                        state,
                        last_sequence: next - 1,
                        last_time_ms,
                    });
                }
                Err(e) => return Err(e.into()),
            };
            let kind = raw
                .headers
                .get(TROGON_EVENT_TYPE)
                .context("claim event missing type")?
                .as_str();
            let event =
                v1::TaskClaimEvent::decode(EventData::new(kind, &raw.payload))?.context("invalid claim event")?;
            state = state.evolve(&event)?;
            last_time_ms = Some(raw.time.unix_timestamp_nanos() / 1_000_000);
            next = raw.sequence.checked_add(1).context("exhausted claim sequence")?;
        }
    }

    /// Purges the `task_claim` subjects of every board in the tenant whose
    /// claim was won more than `retain_for` ago. See
    /// [`TaskQueue::purge_settled_claims`].
    pub async fn purge_settled_claims_tenant(&self, retain_for: Duration) -> Result<ClaimRetention> {
        let mut total = ClaimRetention::default();
        for board in self.store.tenant_board_ids().await? {
            let pass = self.purge_settled_claims(&board, retain_for).await?;
            total.purged = total.purged.saturating_add(pass.purged);
            total.retained = total.retained.saturating_add(pass.retained);
        }
        Ok(total)
    }

    /// Purges the `task_claim` subjects of `board` whose claim was won more
    /// than `retain_for` ago, so finished claims do not accumulate.
    ///
    /// This is the operator or scheduled maintenance pass that ADR 0029 keeps
    /// out of the command path: no claim command calls it. Only a won claim
    /// is eligible, because `Won` is the only state no command appends to.
    /// Idle and pinned claims stay, since a retry with the same idempotency
    /// key resumes them and a pinned claim may still have a grant in flight.
    /// A won claim younger than `retain_for` stays too, so a caller retrying
    /// with the same key inside that window still gets its original task.
    /// After the purge, the same key opens a fresh claim from an empty
    /// stream. The purge is bounded by the last sequence it read, so it can
    /// never remove an event it did not inspect.
    pub async fn purge_settled_claims(&self, board: &str, retain_for: Duration) -> Result<ClaimRetention> {
        board_id(board)?;
        let retain_ms = i128::try_from(retain_for.as_millis()).context("claim retention overflows")?;
        let cutoff_ms = i128::from(clock_ms()?) - retain_ms;
        let prefix = claim_subject(board, "");
        let mut subjects = self.store.stream().info_with_subjects(format!("{prefix}*")).await?;
        let mut ids = Vec::new();
        while let Some(subject) = subjects.next().await {
            let (subject, _) = subject?;
            ids.push(
                subject
                    .strip_prefix(&prefix)
                    .context("invalid claim subject")?
                    .to_owned(),
            );
        }
        let mut report = ClaimRetention::default();
        for id in ids {
            let history = self.claim_history(board, &id).await?;
            let settled = match &history.state {
                TaskClaimState::Won(_) => history.last_time_ms.is_some_and(|at| at <= cutoff_ms),
                _ => false,
            };
            if !settled {
                report.retained = report.retained.saturating_add(1);
                continue;
            }
            let bound = history
                .last_sequence
                .checked_add(1)
                .context("exhausted claim sequence")?;
            self.store
                .stream()
                .purge()
                .filter(claim_subject(board, &id))
                .sequence(bound)
                .await?;
            report.purged = report.purged.saturating_add(1);
        }
        Ok(report)
    }

    pub(super) async fn opening_for_poll(
        &self,
        board: &str,
        id: &str,
        req: &ClaimNext,
        manage: bool,
        workload: bool,
    ) -> Result<Option<Opening>> {
        if !matches!(self.claim_state(board, id).await?.0, TaskClaimState::Empty) {
            return Ok(Some(Opening::Existing));
        }
        Box::pin(self.tick(board)).await?;
        let Some(candidate) = self.choose_rows(board, req, manage, workload).await? else {
            return Ok(None);
        };
        Ok(Some(Opening::FirstPin(v1::ClaimPinned {
            attempt: 1,
            root_revision: candidate.revision,
            thread: candidate.thread,
            now_ms: clock_ms()?,
        })))
    }

    pub(super) async fn open_claim(&self, board: &str, id: &str, req: &ClaimNext, mode: Opening) -> Result<bool> {
        let candidate = match mode {
            Opening::FirstPin(pin) => Some(pin),
            Opening::Existing => None,
        };
        let command = OpenTaskClaim::new(id.into(), opening(req), candidate)?;
        let adapter = self.store.aggregate(board, Family::TaskClaim)?;
        match DeciderRuntime::new(&adapter, Native)
            .execute(&command)
            .with_headers(Headers::from_entries([("board", board)])?)
            .await
        {
            Ok(_) => Ok(true),
            Err(CommandError::Decision(DecisionError::Terminal {
                state: TaskClaimState::Won(winner),
                ..
            })) => {
                ensure!(command.matches_request(&winner), ClaimError::KeyConflict);
                Ok(true)
            }
            Err(error) => {
                let error = anyhow::Error::from(error);
                if matches!(
                    error.chain().find_map(|cause| cause.downcast_ref::<ClaimError>()),
                    Some(ClaimError::AlreadyApplied)
                ) {
                    Ok(true)
                } else if is_revision_conflict(&error) {
                    Ok(false)
                } else {
                    Err(error)
                }
            }
        }
    }

    pub(super) async fn advance_claim(&self, board: &str, id: &str, transition: impl Into<Event>) -> Result<()> {
        let command = TaskClaimCommand {
            subject_id: id.into(),
            transition: transition.into(),
        };
        let adapter = self.store.aggregate(board, Family::TaskClaim)?;
        if let Err(error) = DeciderRuntime::new(&adapter, Native)
            .execute(&command)
            .with_headers(Headers::from_entries([("board", board)])?)
            .await
        {
            if let CommandError::Decision(DecisionError::Terminal {
                state: TaskClaimState::Won(winner),
                ..
            }) = error
            {
                if let Event::Opened(candidate) = &command.transition {
                    ensure!(winner.request == **candidate, ClaimError::KeyConflict);
                }
                return Ok(());
            }
            let error = anyhow::Error::from(error);
            if !is_revision_conflict(&error)
                && !matches!(
                    error.chain().find_map(|cause| cause.downcast_ref::<ClaimError>()),
                    Some(ClaimError::AlreadyApplied | ClaimError::InvalidTransition)
                )
            {
                return Err(error);
            }
        }
        Ok(())
    }

    async fn first_thread_sequence(&self, board: &str, thread: &str) -> Result<u64> {
        let subject = self.subject(board, thread).await?;
        Ok(self
            .store
            .stream()
            .raw_message_builder()
            .sequence(1)
            .next_by_subject(subject.as_str())
            .send()
            .await?
            .sequence)
    }

    pub(super) async fn finish_pin(
        &self,
        board: &str,
        id: &str,
        req: &ClaimNext,
        attempt: (&v1::ClaimPinned, u64),
        claimant: &Claimant,
    ) -> Result<()> {
        let (pin, pin_sequence) = attempt;
        let mut command = grant(req, pin, claimant);
        let seen = match self.store.observe_thread(board, &pin.thread).await {
            Err(error) if crate::ResolveError::is_deleted(&error) => {
                return self
                    .advance_claim(
                        board,
                        id,
                        v1::ClaimMissed {
                            attempt: pin.attempt,
                            reason: "deleted".into(),
                        },
                    )
                    .await;
            }
            result => result?,
        };
        let key = command.idempotency_key.as_deref().context("missing claim key")?;
        let expected = command.fingerprint()?;
        let close = ThreadCommand {
            action: ThreadAction::CloseClaimAttempt {
                request: key.into(),
                attempt: pin.attempt,
                if_revision: pin.root_revision,
            },
            ..command.clone()
        };
        let closed = close.fingerprint()?;
        let effect: Option<Event> = if let Some(receipt) = seen.state.receipt(&req.actor, key) {
            if receipt.fingerprint.as_slice() == expected {
                Some(
                    v1::ClaimWon {
                        attempt: pin.attempt,
                        thread: pin.thread.clone(),
                    }
                    .into(),
                )
            } else {
                ensure!(receipt.fingerprint.as_slice() == closed, ThreadError::KeyConflict);
                Some(
                    v1::ClaimMissed {
                        attempt: pin.attempt,
                        reason: "closed".into(),
                    }
                    .into(),
                )
            }
        } else if seen.position.is_none()
            || seen.state.root().is_none()
            || (seen.position.is_some_and(|p| p.as_u64() > pin_sequence)
                && self.first_thread_sequence(board, &pin.thread).await? > pin_sequence)
        {
            Some(
                v1::ClaimMissed {
                    attempt: pin.attempt,
                    reason: "no_thread".into(),
                }
                .into(),
            )
        } else if seen.state.root().is_some_and(|root| root.revision > pin.root_revision) {
            Some(
                v1::ClaimMissed {
                    attempt: pin.attempt,
                    reason: "revision_conflict".into(),
                }
                .into(),
            )
        } else {
            let denied = !self
                .store
                .linked_task_claims(
                    board,
                    std::slice::from_ref(&pin.thread),
                    &req.actor,
                    claimant.is_workload,
                )
                .await?
                .is_empty();
            if let ThreadAction::ClaimReady { now_ms, .. } = &mut command.action {
                *now_ms = clock_ms()?;
            }
            let target = if denied
                || matches!(
                    seen.state
                        .decide(&ThreadWrite::new(&command, self.store.live_run_details)?),
                    Err(ThreadError::Locked | ThreadError::WorkloadRequired | ThreadError::Task(_))
                ) {
                &close
            } else {
                &command
            };
            if let Err(error) = self.store.commit_thread(board, target, &seen).await
                && !is_revision_conflict(&error)
                && !error.chain().any(|cause| {
                    matches!(
                        cause.downcast_ref::<ThreadError>(),
                        Some(
                            ThreadError::AlreadyApplied { .. }
                                | ThreadError::KeyConflict
                                | ThreadError::Locked
                                | ThreadError::WorkloadRequired
                        )
                    )
                })
            {
                return Err(error);
            }
            #[cfg(feature = "test-support")]
            ensure!(
                self.interrupt_at != Some(super::TaskInterruption::AfterThreadAppend),
                "interrupted after claim thread append"
            );
            None
        };
        if let Some(event) = effect {
            self.advance_claim(board, id, event).await?;
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
