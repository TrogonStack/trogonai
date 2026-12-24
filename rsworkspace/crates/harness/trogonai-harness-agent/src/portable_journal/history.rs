//! A history replacement tied to its acknowledged source projection.

use super::{InputDisposition, JournalError, JournalInputId, JournalState, MAX_INPUTS};
use serde::{Deserialize, Serialize};
use trogonai_harness_host::journal::JournalSequence;
use trogonai_harness_session::context_history::prepare_compacted_history;
use trogonai_harness_session::durable_turn::{durable_turn_json, parse_durable_turn};
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn, ContextHistoryCut};
use trogonai_harness_types::{ContentHash, HistoryTurn};

/// The journal position and exact canonical history a compaction read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryWitness {
    sequence: JournalSequence,
    history_len: usize,
    context_start: usize,
    digest: ContentHash,
}

/// A bounded replacement of model context with its archived source retained.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryReplacement {
    source: HistoryWitness,
    summary: CompactedSummaryHistoryTurn,
    prefix: Option<AssistantHistoryTurn>,
    cut: Option<ContextHistoryCut>,
    input: Option<JournalInputId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HistoryProjection {
    source: HistoryWitness,
    target_start: usize,
}

fn digest(history: &[HistoryTurn], context_start: usize, images: &[super::images::HistoryImages]) -> ContentHash {
    let turns: Vec<_> = history.iter().map(durable_turn_json).collect();
    let images: Vec<_> = images
        .iter()
        .filter(|entry| entry.turn < history.len())
        .map(|entry| {
            (
                entry.turn,
                entry
                    .results
                    .iter()
                    .map(super::JournalToolResult::named)
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    let bytes = if images.is_empty() {
        serde_json::to_vec(&(context_start, turns))
    } else {
        serde_json::to_vec(&(context_start, turns, images))
    };
    #[expect(
        clippy::expect_used,
        reason = "history turns and images are typed values that always serialize"
    )]
    let bytes = bytes.expect("history JSON");
    ContentHash::of(&bytes)
}

fn canonical_summary(summary: CompactedSummaryHistoryTurn) -> Result<CompactedSummaryHistoryTurn, JournalError> {
    if !summary.legacy.root_user_messages.is_empty() || !summary.legacy.permission_feedback.is_empty() {
        return Err(JournalError::Invalid);
    }
    let value = durable_turn_json(&HistoryTurn::CompactedSummary(summary));
    match parse_durable_turn(&value).map_err(|_| JournalError::Invalid)? {
        HistoryTurn::CompactedSummary(summary) => Ok(summary),
        _ => Err(JournalError::Invalid),
    }
}

fn canonical_prefix(prefix: AssistantHistoryTurn) -> Result<AssistantHistoryTurn, JournalError> {
    let value = durable_turn_json(&HistoryTurn::Assistant(Box::new(prefix)));
    match parse_durable_turn(&value).map_err(|_| JournalError::Invalid)? {
        HistoryTurn::Assistant(mut prefix) => {
            super::codec::without_images(&mut prefix.execution);
            Ok(*prefix)
        }
        _ => Err(JournalError::Invalid),
    }
}

impl JournalState {
    /// The exact acknowledged history projection a replacement must name.
    #[must_use]
    pub fn history_witness(&self) -> HistoryWitness {
        HistoryWitness {
            sequence: self.sequence,
            history_len: self.history.len(),
            context_start: self.context_start,
            digest: digest(&self.canonical_history(), self.context_start, &self.history_images),
        }
    }

    /// Constructs a replacement over this acknowledged source, without applying it.
    pub fn prepare_history_replacement(
        &self,
        summary: CompactedSummaryHistoryTurn,
        prefix: Option<AssistantHistoryTurn>,
        cut: Option<ContextHistoryCut>,
        input: Option<JournalInputId>,
    ) -> Result<HistoryReplacement, JournalError> {
        let replacement = HistoryReplacement {
            source: self.history_witness(),
            summary: self.canonical_replacement_summary(summary, prefix.is_some())?,
            prefix: prefix.map(canonical_prefix).transpose()?,
            cut,
            input,
        };
        let mut check = self.clone();
        check.replace_history(&replacement)?;
        Ok(replacement)
    }

    fn canonical_replacement_summary(
        &self,
        mut summary: CompactedSummaryHistoryTurn,
        has_prefix: bool,
    ) -> Result<CompactedSummaryHistoryTurn, JournalError> {
        summary.removed_turn_count =
            trogonai_harness_session::context_history::raw_history_turn_count(&self.history) + usize::from(has_prefix);
        summary.compaction_count =
            self.history.len() - trogonai_harness_session::context_history::raw_history_turn_count(&self.history) + 1;
        canonical_summary(summary)
    }

    /// Where the journal's currently visible model context begins.
    #[must_use]
    pub const fn context_history_start(&self) -> usize {
        self.context_start
    }

    /// Whether a canonical history is an authenticated prior projection.
    /// Legacy arbitrary replacements provide no compaction witness.
    #[must_use]
    pub fn authenticates_history(&self, history: &[HistoryTurn], context_start: usize) -> bool {
        if !self.history.starts_with(history) {
            return false;
        }
        let expected = self
            .projections
            .iter()
            .filter(|projection| projection.target_start < history.len())
            .map(|projection| projection.target_start)
            .next_back()
            .unwrap_or(0);
        context_start == expected
    }

    pub(super) fn replace_history(
        &mut self,
        replacement: &HistoryReplacement,
    ) -> Result<Vec<HistoryTurn>, JournalError> {
        let prefix = replacement.prefix.clone().map(canonical_prefix).transpose()?;
        if replacement.source != self.history_witness()
            || replacement.prefix != prefix
            || replacement.summary
                != self.canonical_replacement_summary(replacement.summary.clone(), replacement.prefix.is_some())?
            || replacement.summary.summary.trim().is_empty()
            || replacement
                .prefix
                .as_ref()
                .is_some_and(|prefix| !prefix.assistant.is_empty())
            || self.projections.len() >= MAX_INPUTS
            || (replacement.input.is_some() && self.open.is_some())
        {
            return Err(JournalError::Invalid);
        }
        if let Some(prefix) = &replacement.prefix
            && self
                .open
                .as_ref()
                .is_none_or(|open| prefix.user != open.checkpoint().user)
        {
            return Err(JournalError::Invalid);
        }
        let mut history = self.history.clone();
        if let Some(prefix) = &replacement.prefix {
            history.push(HistoryTurn::Assistant(Box::new(prefix.clone())));
        }
        let raw = trogonai_harness_session::context_history::raw_history_turn_count(&history[self.context_start..]);
        if replacement
            .cut
            .is_some_and(|cut| cut.turns > raw || (cut.turns == raw && (cut.tool_steps != 0 || cut.steering != 0)))
        {
            return Err(JournalError::Invalid);
        }
        let retained = match replacement.cut {
            Some(cut) => prepare_compacted_history(&history[self.context_start..], replacement.summary.clone(), cut)
                .map_err(|_| JournalError::Invalid)?,
            None => vec![HistoryTurn::CompactedSummary(replacement.summary.clone())],
        };
        let target_start = history.len();
        let mut history_images = self.history_images.clone();
        if let Some(cut) = replacement.cut {
            for ((source, _), (offset, target)) in history
                .iter()
                .enumerate()
                .skip(self.context_start)
                .filter(|(_, turn)| !matches!(turn, HistoryTurn::CompactedSummary(_)))
                .skip(cut.turns)
                .zip(retained.iter().enumerate().skip(1))
            {
                if let Some(original) = self.history_images.iter().find(|entry| entry.turn == source) {
                    let results: Vec<_> = original
                        .results
                        .iter()
                        .filter(|record| {
                            target.execution().is_some_and(|execution| {
                                execution
                                    .tool_steps
                                    .iter()
                                    .flat_map(|step| &step.tool_results)
                                    .any(|result| super::images::same_result(record, result))
                            })
                        })
                        .cloned()
                        .collect();
                    if !results.is_empty() {
                        history_images.push(super::images::HistoryImages {
                            turn: target_start + offset,
                            results,
                        });
                    }
                }
            }
        }
        history.extend(retained);
        if history.len() > crate::kernel_checkpoint::MAX_HISTORY_TURNS {
            return Err(JournalError::TooLarge);
        }
        if let Some(id) = &replacement.input {
            let input = self
                .inputs
                .iter_mut()
                .find(|input| input.input.id == *id && input.disposition == InputDisposition::Pending)
                .ok_or(JournalError::Invalid)?;
            input.disposition = InputDisposition::Placed;
            self.end_turn()?;
        }
        self.projections.push(HistoryProjection {
            source: replacement.source.clone(),
            target_start,
        });
        self.context_start = target_start;
        let previous = std::mem::replace(&mut self.history, history);
        self.history_rewrites.bump();
        self.history_images = history_images;
        Ok(previous)
    }

    pub(super) fn validate_projections(&self) -> Result<(), JournalError> {
        if self.context_start > self.history.len() || self.projections.len() > MAX_INPUTS {
            return Err(JournalError::Invalid);
        }
        if self.projections.is_empty() {
            // The same verdict the loop below reaches with no projections, without
            // the canonical copy of the whole history it would build first.
            return if self.context_start == 0 {
                Ok(())
            } else {
                Err(JournalError::Invalid)
            };
        }
        let mut context_start = 0;
        let mut sequence = JournalSequence::default();
        let canonical = self.canonical_history();
        for (index, projection) in self.projections.iter().enumerate() {
            let source = &projection.source;
            if source.context_start != context_start
                || (index > 0 && source.sequence <= sequence)
                || source.sequence >= self.sequence
                || source.history_len < context_start
                || source.history_len > projection.target_start
                || projection.target_start.saturating_sub(source.history_len) > 1
                || projection.target_start >= self.history.len()
                || !matches!(self.history[projection.target_start], HistoryTurn::CompactedSummary(_))
                || source.digest
                    != digest(
                        &canonical[..source.history_len],
                        source.context_start,
                        &self.history_images,
                    )
            {
                return Err(JournalError::Invalid);
            }
            context_start = projection.target_start;
            sequence = source.sequence;
        }
        if context_start != self.context_start {
            return Err(JournalError::Invalid);
        }
        Ok(())
    }
}
