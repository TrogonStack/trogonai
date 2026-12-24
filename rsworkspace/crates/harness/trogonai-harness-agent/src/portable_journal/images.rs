use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use trogonai_harness_types::{ExecutionMemory, HistoryTurn, PersistedToolResult, ToolImage};

use super::{JournalError, JournalEvent, JournalState, JournalToolResult};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HistoryImages {
    pub turn: usize,
    pub results: Vec<JournalToolResult>,
}

pub(super) type EventImages = Vec<Vec<JournalToolResult>>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageValue {
    value: Value,
    images: Vec<JournalToolResult>,
}

#[expect(clippy::expect_used, reason = "a JSON value and typed tool results always serialize")]
pub(super) fn wrap(value: Value, images: &[JournalToolResult]) -> Value {
    serde_json::to_value(ImageValue {
        value,
        images: images.iter().map(JournalToolResult::named).collect(),
    })
    .expect("typed journal image value")
}

pub(super) fn unwrap(value: &Value) -> Result<(Value, Vec<JournalToolResult>), JournalError> {
    let value: ImageValue = serde_json::from_value(value.clone()).map_err(|_| JournalError::Invalid)?;
    if value
        .images
        .iter()
        .any(|result| !result.stored_images.is_empty() && !result.images.is_empty())
    {
        return Err(JournalError::Invalid);
    }
    Ok((value.value, value.images))
}

pub(super) fn same_result(record: &JournalToolResult, result: &PersistedToolResult) -> bool {
    record.call == result.call
        && record.tool_name == result.tool_name
        && record.status == result.status
        && record.output == result.output
}

fn validate_sources<'a>(
    records: &[JournalToolResult],
    known: impl Iterator<Item = &'a JournalToolResult> + Clone,
) -> Result<(), JournalError> {
    for record in records {
        let matching = || {
            known.clone().filter(|previous| {
                previous.call == record.call
                    && previous.tool_name == record.tool_name
                    && previous.status == record.status
                    && previous.output == record.output
                    && (!previous.stored_images.is_empty() || !previous.images.is_empty())
            })
        };
        if matching().next().is_some() && !matching().any(|previous| previous == record) {
            return Err(JournalError::Invalid);
        }
    }
    Ok(())
}

pub(super) fn same_images(record: &JournalToolResult, images: &[ToolImage]) -> bool {
    if record.stored_images.is_empty() {
        record.images == images
    } else {
        record.stored_images.len() == images.len()
            && record.stored_images.iter().zip(images).all(|(stored, image)| {
                stored.sha256 == super::ImageDigest::of(image) && stored.mime_type == image.mime_type
            })
    }
}

pub(super) fn validate(execution: Option<&ExecutionMemory>, records: &[JournalToolResult]) -> Result<(), JournalError> {
    let mut ids = HashSet::new();
    for record in records {
        if !ids.insert(&record.call)
            || (record.stored_images.is_empty() && record.images.is_empty())
            || (!record.stored_images.is_empty() && !record.images.is_empty() && !same_images(record, &record.images))
        {
            return Err(JournalError::Invalid);
        }
        let Some(execution) = execution else {
            return Err(JournalError::Invalid);
        };
        let mut matching = execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .filter(|result| result.call == record.call);
        let result = matching.next().ok_or(JournalError::Invalid)?;
        if matching.next().is_some()
            || !same_result(record, result)
            || (!result.memory.images().is_empty() && !same_images(record, result.memory.images()))
        {
            return Err(JournalError::Invalid);
        }
    }
    Ok(())
}

pub(super) fn overlay(execution: &mut ExecutionMemory, records: &[JournalToolResult]) {
    for result in execution.tool_steps.iter_mut().flat_map(|step| &mut step.tool_results) {
        let Some(record) = records.iter().find(|record| same_result(record, result)) else {
            continue;
        };
        if let Some(cause) = record.images_lost {
            result.memory = result.memory.clone().marking_images_unavailable_because(Some(cause));
        } else if !record.images.is_empty() {
            result.memory = result.memory.clone().carrying(record.images.clone());
        }
    }
}

pub(super) fn clear(execution: &mut ExecutionMemory, records: &[JournalToolResult]) {
    for result in execution.tool_steps.iter_mut().flat_map(|step| &mut step.tool_results) {
        if records.iter().any(|record| same_result(record, result)) {
            result.memory = result.memory.clone().carrying(Vec::new());
        }
    }
}

impl JournalState {
    pub(super) fn image_evidence(&self) -> impl Iterator<Item = &JournalToolResult> + Clone {
        self.open
            .iter()
            .flat_map(|open| open.results.iter().chain(&open.images))
            .chain(self.history_images.iter().flat_map(|turn| &turn.results))
    }

    pub(super) fn canonical_history(&self) -> Vec<HistoryTurn> {
        let mut history = self.history.clone();
        for retained in &self.history_images {
            if let Some(execution) = history.get_mut(retained.turn).and_then(HistoryTurn::execution_mut) {
                clear(execution, &retained.results);
            }
        }
        history
    }

    pub(super) fn canonical_image_state(&self) -> Self {
        let mut state = self.clone();
        state.history = self.canonical_history();
        for retained in &mut state.history_images {
            retained.results = retained.results.iter().map(JournalToolResult::named).collect();
        }
        if let Some(open) = &mut state.open {
            clear(&mut open.progress.checkpoint.execution, &open.images);
            open.results = open.results.iter().map(JournalToolResult::named).collect();
            open.images = open.images.iter().map(JournalToolResult::named).collect();
        }
        state
    }

    pub(super) fn validate_images(&self) -> Result<(), JournalError> {
        let mut bytes = 0;
        for record in self.image_evidence() {
            super::charge_images(&mut bytes, &record.images)?;
        }
        if let Some(open) = &self.open {
            validate(Some(&open.progress.checkpoint.execution), &open.images)?;
        }
        let mut positions = HashSet::new();
        for retained in &self.history_images {
            if !positions.insert(retained.turn) || retained.results.is_empty() {
                return Err(JournalError::Invalid);
            }
            validate(
                self.history.get(retained.turn).and_then(HistoryTurn::execution),
                &retained.results,
            )?;
        }
        Ok(())
    }

    pub(super) fn apply_image_event(
        &mut self,
        previous: &Self,
        event: &JournalEvent,
        images: Option<EventImages>,
    ) -> Result<(), JournalError> {
        match event {
            JournalEvent::TurnProgress(_) => {
                let records = match images {
                    Some(mut images) if images.len() == 1 => images.remove(0),
                    Some(_) => return Err(JournalError::Invalid),
                    None => Vec::new(),
                };
                validate_sources(
                    &records,
                    previous
                        .open
                        .iter()
                        .flat_map(|open| open.results.iter().chain(&open.images)),
                )?;
                self.open.as_mut().ok_or(JournalError::Invalid)?.images = records;
            }
            JournalEvent::TurnCommitted(_) => {
                let records = match images {
                    Some(mut images) if images.len() == 1 => images.remove(0),
                    Some(_) => return Err(JournalError::Invalid),
                    None => Vec::new(),
                };
                validate_sources(
                    &records,
                    previous
                        .open
                        .iter()
                        .flat_map(|open| open.results.iter().chain(&open.images)),
                )?;
                if !records.is_empty() {
                    self.history_images.push(HistoryImages {
                        turn: self.history.len().checked_sub(1).ok_or(JournalError::Invalid)?,
                        results: records,
                    });
                }
            }
            JournalEvent::HistoryReplaced(_) => {
                let images = match images {
                    Some(images) if images.len() == self.history.len() => images,
                    Some(_) => return Err(JournalError::Invalid),
                    None => vec![Vec::new(); self.history.len()],
                };
                for records in &images {
                    validate_sources(records, previous.image_evidence())?;
                }
                self.history_images = images
                    .into_iter()
                    .enumerate()
                    .filter_map(|(turn, results)| (!results.is_empty()).then_some(HistoryImages { turn, results }))
                    .collect();
            }
            _ => {
                if images.is_some() {
                    return Err(JournalError::Invalid);
                }
                if let Some(open) = &mut self.open {
                    open.images = retained_for(
                        Some(&open.progress.checkpoint.execution),
                        previous
                            .open
                            .iter()
                            .flat_map(|open| open.results.iter().chain(&open.images)),
                    )?;
                }
            }
        }
        self.validate_images()
    }
}

pub(super) fn retained_for<'a>(
    execution: Option<&ExecutionMemory>,
    known: impl Iterator<Item = &'a JournalToolResult> + Clone,
) -> Result<Vec<JournalToolResult>, JournalError> {
    let mut retained = Vec::new();
    if let Some(execution) = execution {
        for result in execution.tool_steps.iter().flat_map(|step| &step.tool_results) {
            let mut matching = known.clone().filter(|record| {
                same_result(record, result)
                    && (!record.stored_images.is_empty() || !record.images.is_empty())
                    && (result.memory.images().is_empty() || same_images(record, result.memory.images()))
            });
            if let Some(record) = matching.next() {
                if matching.any(|other| other != record) {
                    return Err(JournalError::Invalid);
                }
                retained.push(record.named());
            }
        }
    }
    Ok(retained)
}
