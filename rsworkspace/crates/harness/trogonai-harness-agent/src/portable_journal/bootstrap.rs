use trogonai_harness_session::durable_state::DurableSessionState;

use super::{InputDisposition, InputKind, Journal, JournalError, JournalEvent, JournalState, codec};
use trogonai_harness_host::journal::JournalStoreError;

impl JournalState {
    /// Whether every pending input is a plain follow-up whose blocks are all
    /// text, so it can wait behind a resumed turn without carrying an
    /// operation, an image, or another block kind.
    #[must_use]
    pub fn pending_text_only(&self) -> bool {
        self.pending_inputs().all(|input| {
            input.input.kind == InputKind::FollowUp
                && input.input.operation.is_none()
                && serde_json::from_str::<Vec<serde_json::Value>>(&input.input.text).is_ok_and(|blocks| {
                    !blocks.is_empty()
                        && blocks.iter().all(|block| {
                            block.as_object().is_some_and(|object| {
                                object.len() == 2
                                    && object.get("type").and_then(serde_json::Value::as_str) == Some("text")
                                    && object.get("text").and_then(serde_json::Value::as_str).is_some()
                            })
                        })
                })
        })
    }

    fn input_only(&self) -> bool {
        let expected = Self {
            sequence: self.sequence,
            inputs: self.inputs.clone(),
            ..Self::default()
        };
        *self == expected
            && self.sequence.get() == u64::try_from(self.inputs.len()).unwrap_or(u64::MAX)
            && self.inputs.iter().all(|input| {
                input.disposition == InputDisposition::Pending
                    && input.turn == expected.turn
                    && input.input.kind == InputKind::FollowUp
                    && input.input.operation.is_none()
            })
    }

    /// Checks a completed text baseline without mutating acknowledged input.
    /// The host must obtain the baseline from its retained canonical owner.
    pub fn validate_completed_baseline(&self, baseline: &DurableSessionState) -> Result<(), JournalError> {
        if !self.pending_text_only()
            || baseline.recovery_checkpoint.is_some()
            || baseline.history.context_start() != 0
            || baseline.history.turns().iter().any(|turn| {
                turn.user()
                    .is_some_and(|user| !user.images.is_empty() || user.work_id.is_some())
                    || turn.execution().is_some_and(|execution| {
                        execution.tool_steps.iter().any(|step| {
                            step.tool_results.iter().any(|result| {
                                result.memory.has_images()
                                    || result.memory.images_unavailable()
                                    || result.memory.image_handle().is_some()
                            })
                        })
                    })
            })
        {
            return Err(JournalError::Invalid);
        }
        let event = JournalEvent::HistoryReplaced(baseline.history.turns().to_vec());
        let bytes = codec::encode_event(self.sequence.successor()?, self.turn, &event)?;
        if codec::decode_event(&bytes)?.2 != event {
            return Err(JournalError::Invalid);
        }
        if self.input_only() {
            return Ok(());
        }
        if self.history.is_empty()
            || self.open.is_some()
            || self.history != baseline.history.turns()
            || self.context_start != 0
            || !self.authenticates_history(baseline.history.turns(), 0)
            || !self.external.is_empty()
            || self.subscriptions != Default::default()
        {
            return Err(JournalError::Invalid);
        }
        Ok(())
    }
}

impl Journal {
    /// Initializes an input-only journal from its host-owned completed baseline.
    /// Call through the current claimed store while retaining canonical exclusion.
    pub async fn initialize_completed_baseline(&mut self, baseline: &DurableSessionState) -> Result<(), JournalError> {
        if self.id.as_str() != baseline.id.as_str() {
            return Err(JournalError::Invalid);
        }
        self.merge_inputs().await?;
        for _ in 0..4 {
            self.state.validate_completed_baseline(baseline)?;
            if self.state.history == baseline.history.turns() {
                return Ok(());
            }
            if !self.state.input_only() {
                return Err(JournalError::Invalid);
            }
            match self
                .append(JournalEvent::HistoryReplaced(baseline.history.turns().to_vec()))
                .await
            {
                Err(JournalError::Store(JournalStoreError::Fenced | JournalStoreError::ConflictingAppend)) => {
                    let latest = Self::open_knowing(self.store.clone(), self.id.clone(), &self.state).await?;
                    self.validate_input_extension(&latest)?;
                    if latest.cursor.sequence <= self.cursor.sequence {
                        return Err(JournalStoreError::Fenced.into());
                    }
                    *self = latest;
                }
                result => return result.map(|_| ()),
            }
        }
        self.fence();
        Err(JournalStoreError::Fenced.into())
    }
}
