use std::collections::{BTreeMap, BTreeSet};

use buffa::MessageName;
use trogon_decider_runtime::StreamPosition;

use crate::{SessionError, history::History, original::Wire, wire};

/// Recorded Session charges grouped by currency at an authenticated stream position.
/// Totals cover only priced, final outcomes. Check the separate counts before
/// interpreting a subtotal. An empty map does not mean zero cost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSpend {
    position: StreamPosition,
    totals_micros: BTreeMap<String, i128>,
    unpriced_count: usize,
    partial_count: usize,
    anomaly_count: usize,
    unresolved_count: usize,
}

impl SessionSpend {
    pub fn position(&self) -> StreamPosition {
        self.position
    }

    /// Millionths of a currency unit. An explicit zero retains its currency.
    pub fn totals_micros(&self) -> &BTreeMap<String, i128> {
        &self.totals_micros
    }

    pub fn unpriced_count(&self) -> usize {
        self.unpriced_count
    }

    pub fn partial_count(&self) -> usize {
        self.partial_count
    }

    /// Distinct message IDs with conflicting or unbound outcomes.
    pub fn anomaly_count(&self) -> usize {
        self.anomaly_count
    }

    /// Assistant starts across all attempts without a matching terminal fact.
    pub fn unresolved_count(&self) -> usize {
        self.unresolved_count
    }

    pub(super) fn from_history(wire: &Wire, history: &History) -> Result<Self, SessionError> {
        // Active turn evidence drops starts on retirement. Count distinct
        // authenticated deliveries across the full Session, including retries.
        let starts = history
            .originals
            .iter()
            .filter(|(event, _, _)| event.r#type == wire::AssistantMessageStarted::FULL_NAME)
            .map(|(event, _, _)| event.id)
            .collect::<BTreeSet<_>>();
        let mut spend = Self {
            position: history.position,
            totals_micros: BTreeMap::new(),
            unpriced_count: 0,
            partial_count: 0,
            anomaly_count: history.outcomes.anomalies.len(),
            unresolved_count: starts
                .len()
                .checked_sub(history.outcomes.first.len())
                .ok_or(SessionError::UnsupportedHistory)?,
        };
        for (_, index) in history.outcomes.first.values() {
            let (event, original, _) = history.originals.get(*index).ok_or(SessionError::UnsupportedHistory)?;
            let usage = outcome_usage(wire, &event.r#type, original)?;
            spend.observe(usage.as_ref())?;
        }
        Ok(spend)
    }

    fn observe(&mut self, usage: Option<&wire::TokenUsage>) -> Result<(), SessionError> {
        if let Some(completeness) = usage.and_then(|value| value.completeness) {
            match completeness.as_known() {
                Some(wire::UsageCompleteness::Partial) => {
                    self.partial_count += 1;
                    return Ok(());
                }
                Some(wire::UsageCompleteness::Final) => {}
                _ => return Err(SessionError::MalformedWire),
            }
        }
        let Some(cost) = usage.and_then(|value| value.cost.as_option()) else {
            self.unpriced_count += 1;
            return Ok(());
        };
        if cost.currency_code.len() != 3 || !cost.currency_code.bytes().all(|byte| byte.is_ascii_uppercase()) {
            return Err(SessionError::MalformedWire);
        }
        // A bounded history of i64 amounts fits in i128.
        *self.totals_micros.entry(cost.currency_code.clone()).or_default() += i128::from(cost.amount_micros);
        Ok(())
    }
}

fn outcome_usage(wire: &Wire, event_type: &str, original: &[u8]) -> Result<Option<wire::TokenUsage>, SessionError> {
    match event_type {
        wire::AssistantMessageCompleted::FULL_NAME => {
            let value: wire::AssistantMessageCompleted = wire.decode(original)?;
            let message = value.message.as_option().ok_or(SessionError::UnsupportedHistory)?;
            Ok(message.usage.as_option().cloned())
        }
        wire::AssistantMessageFailed::FULL_NAME => {
            let value: wire::AssistantMessageFailed = wire.decode(original)?;
            Ok(value.usage.as_option().cloned())
        }
        _ => Err(SessionError::UnsupportedHistory),
    }
}

#[cfg(test)]
mod tests;
