//! Putting a session back where it stands after a run stopped mid-commit.

use std::sync::Arc;

use crate::durable_state::DurableSessionState;
use crate::event_log::ReplacementReason;
use crate::log::{
    FailedTailDisposition, LockKind, MarkerError, Options, commit_lock_name, durable_states_equal, managed_leaf,
    open_managed_file, require_intent_absent, rollback_tail, validate_live_position,
};
use crate::log_markers::{
    AUTHORITY_INTENT_FILE, DecodedWatermark, EVENTS_FILE, OpenMode, PUBLICATION_INTENT_FILE, watermark_name,
};
use crate::replay::replay_exact_position;
use crate::writable::commit::{
    CommitError, confirm_writable_namespace, expected_tail_matches, maintain_canonical_log_after_commit,
    publish_prepared_tail,
};
use crate::writable::{SessionHost, WritableSession};

impl WritableSession {
    /// Writes a kept tail down again, and the session it was meant to leave.
    ///
    /// Where the session stands decides what is left to do. If it already
    /// stands where the tail proposed, the tail landed and only the record has
    /// to catch up. If it stands where the tail started from, either those
    /// exact bytes are published now or the log is cut back to before them.
    /// Anything else means nobody can say whether the tail landed, and saying
    /// so is the only honest answer.
    ///
    /// A refusal puts the tail back, so the next attempt has the same choice
    /// this one had.
    ///
    /// # Errors
    ///
    /// See [`CommitError`].
    pub async fn retry_degraded_with_state_replacement(
        &mut self,
        current_state: DurableSessionState,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<(), CommitError> {
        let Some(failed) = self.degraded_tail.take() else {
            return Ok(());
        };

        if let Err(error) = confirm_writable_namespace(self, options, host).await {
            self.degraded_tail = Some(failed);
            return Err(error);
        }

        if self.position == failed.proposed {
            match expected_tail_matches(self, &failed).await {
                Ok(true) => {}
                Ok(false) => {
                    self.degraded_tail = Some(failed);
                    return Err(CommitError::Indeterminate);
                }
                Err(error) => {
                    self.degraded_tail = Some(failed);
                    return Err(error);
                }
            }
            if durable_states_equal(&self.state, &current_state)
                .map_err(|_| CommitError::Marker(MarkerError::InvalidFormat))?
            {
                return Ok(());
            }
            return self.replace_state_after_retry(current_state, options, host).await;
        }

        if self.position != failed.prior {
            self.degraded_tail = Some(failed);
            return Err(CommitError::Indeterminate);
        }

        let exact = match expected_tail_matches(self, &failed).await {
            Ok(exact) => exact,
            Err(error) => {
                self.degraded_tail = Some(failed);
                return Err(error);
            }
        };
        if exact {
            let workspace_root = self.state.workspace_root.clone();
            self.prepare_commit_lifecycle(&workspace_root, options, host.cancel)
                .await?;
            let published =
                publish_prepared_tail(self, failed, FailedTailDisposition::RetryExpectedTail, options, host).await;
            if let Err(error) = published {
                self.abort_commit_lifecycle();
                return Err(error);
            }
            self.publish_commit_lifecycle(host.tracer).await;
            maintain_canonical_log_after_commit(self, options, host).await?;
            if durable_states_equal(&self.state, &current_state)
                .map_err(|_| CommitError::Marker(MarkerError::InvalidFormat))?
            {
                return Ok(());
            }
            return self.replace_state_after_retry(current_state, options, host).await;
        }

        let dir = Arc::clone(self.log.store().handle());
        let mut log = match open_managed_file(dir.as_ref(), EVENTS_FILE, OpenMode::Writable).await {
            Ok(log) => log,
            Err(error) => {
                self.degraded_tail = Some(failed);
                return Err(error.into());
            }
        };
        let length = match log.stat().await {
            Ok(stat) => stat.size,
            Err(error) => {
                self.degraded_tail = Some(failed);
                return Err(CommitError::Marker(MarkerError::Host(error)));
            }
        };
        if length < failed.prior.through_event_log_bytes.get() {
            self.degraded_tail = Some(failed);
            return Err(CommitError::Indeterminate);
        }
        if rollback_tail(log.as_mut(), failed.prior).await.is_err() {
            self.degraded_tail = Some(failed);
            return Err(CommitError::Degraded);
        }
        drop(log);

        self.replace_state_after_retry(current_state, options, host).await
    }

    async fn replace_state_after_retry(
        &mut self,
        current_state: DurableSessionState,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<(), CommitError> {
        self.commit_state_replacement(
            current_state,
            ReplacementReason::Recovery,
            FailedTailDisposition::RetryExpectedTail,
            options,
            host,
        )
        .await?;
        Ok(())
    }

    /// Confirms the session still stands where this run believes it does.
    ///
    /// # Errors
    ///
    /// See [`CommitError`].
    pub async fn validate_resume_boundary(
        &mut self,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<(), CommitError> {
        confirm_writable_namespace(self, options, host).await?;
        let dir = Arc::clone(self.log.store().handle());
        validate_live_position(dir.as_ref(), &self.active_id, self.position).await?;
        Ok(())
    }

    /// Writes the watermark again, when everything else already proves it.
    ///
    /// This repairs one thing and nothing else: a watermark whose contents are
    /// wrong while the log, the authority, and the session in memory all agree
    /// on the same boundary. Anything half-written is refused rather than
    /// finished, because a half-written commit is not a boundary anybody
    /// agreed to and this has no way to decide whether it should become one.
    ///
    /// # Errors
    ///
    /// See [`CommitError`].
    pub async fn repair_resume_boundary(
        &mut self,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<(), CommitError> {
        confirm_writable_namespace(self, options, host).await?;
        let store = self.log.store().clone();
        let dir = Arc::clone(store.handle());

        options.crash_points.locking(LockKind::Commit);
        let _commit_lock = store
            .lock(
                &commit_lock_name(),
                options.commit_lock_deadline,
                host.clock.as_ref(),
                host.timer,
                host.cancel,
            )
            .await?;
        require_intent_absent(dir.as_ref(), AUTHORITY_INTENT_FILE).await?;
        require_intent_absent(dir.as_ref(), PUBLICATION_INTENT_FILE).await?;

        let log = open_managed_file(dir.as_ref(), EVENTS_FILE, OpenMode::ReadOnly).await?;
        let length = usize::try_from(log.stat().await.map_err(MarkerError::Host)?.size)
            .map_err(|_| MarkerError::InvalidFormat)?;
        let bytes = log.read_range(0, length).await.map_err(MarkerError::Host)?;
        let source = String::from_utf8(bytes).map_err(|_| MarkerError::InvalidFormat)?;
        let recovered = replay_exact_position(
            &source,
            self.position.log_generation,
            self.position.through_seq,
            self.position.through_event_log_bytes,
        )?;
        if recovered.position != self.position
            || !durable_states_equal(&recovered.state, &self.state)
                .map_err(|_| CommitError::Marker(MarkerError::InvalidFormat))?
        {
            return Err(CommitError::Marker(MarkerError::InvalidFormat));
        }

        let watermark = DecodedWatermark {
            session_id: self.log.session_id().clone(),
            position: self.position,
        };
        let encoded = watermark.encode().map_err(|_| MarkerError::InvalidFormat)?;
        store
            .replace(
                &managed_leaf(&watermark_name(self.position.log_generation))?,
                encoded.as_bytes(),
            )
            .await?;
        validate_live_position(dir.as_ref(), &self.active_id, self.position).await?;
        Ok(())
    }
}
