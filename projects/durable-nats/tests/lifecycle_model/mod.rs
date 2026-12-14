//! Public-history checker for short, complete lifecycle traces.
pub mod model;
mod wire;

use anyhow::{bail, ensure, Result};
use model::{Effect, Operation, Origin, Reply};
use std::collections::BTreeMap;
use std::ops::RangeInclusive;

#[derive(Clone, Debug)]
enum Observation {
    Call {
        now: i64,
        op: Operation,
        outcome: Outcome,
    },
    Publication(Effect),
}

#[derive(Clone, Debug)]
enum Outcome {
    Known { reply: Box<Reply>, connect: bool },
    Lost,
    Silent,
}

#[derive(Clone, Debug)]
pub struct Event {
    window: RangeInclusive<u64>,
    origin: String,
    observation: Observation,
}

/// An optional quiescent recovery interval requires publication of all pending
/// intents by its end. Calls must finish before the interval starts.
pub fn check(events: &[Event], recovery: Option<RangeInclusive<u64>>) -> Result<()> {
    if let Some(interval) = &recovery {
        ensure!(interval.start() < interval.end(), "empty recovery interval");
        for event in events {
            if matches!(event.observation, Observation::Call { .. }) {
                ensure!(
                    event.window.end() < interval.start(),
                    "call overlaps recovery"
                );
            } else {
                ensure!(
                    event.window.end() <= interval.end(),
                    "publication after recovery deadline"
                );
            }
        }
    }
    ensure!(
        events.iter().all(|e| !e.window.is_empty()),
        "inverted call interval"
    );
    let mut search = Search {
        events,
        require_drain: recovery.is_some(),
        used: vec![false; events.len()],
        deepest: 0,
        reason: String::new(),
    };
    if !search.visit(&BTreeMap::new(), 0) {
        bail!(
            "no legal order ({} events matched): {}",
            search.deepest,
            search.reason
        );
    }
    Ok(())
}

struct Search<'a> {
    events: &'a [Event],
    require_drain: bool,
    used: Vec<bool>,
    deepest: usize,
    reason: String,
}

impl Search<'_> {
    fn reject(&mut self, depth: usize, reason: String) {
        if depth >= self.deepest {
            self.deepest = depth;
            self.reason = reason;
        }
    }

    fn visit(&mut self, state: &BTreeMap<String, Origin>, depth: usize) -> bool {
        // An eligible interval has no remaining, strictly earlier completion.
        let remaining = self
            .events
            .iter()
            .enumerate()
            .filter(|(i, _)| !self.used[*i]);
        let Some(first_end) = remaining.map(|(_, e)| *e.window.end()).min() else {
            if self.require_drain {
                for (origin, machine) in state {
                    if !machine.obligations.is_empty() {
                        self.reject(
                            depth,
                            format!(
                                "undelivered obligations in {origin}: {:?}",
                                machine.obligations
                            ),
                        );
                        return false;
                    }
                }
            }
            return true;
        };
        for (index, event) in self.events.iter().enumerate() {
            if self.used[index] || *event.window.start() > first_end {
                continue;
            }
            self.used[index] = true;
            let mut next = state.clone();
            let machine = next.entry(event.origin.clone()).or_default();
            let supported = match &event.observation {
                Observation::Call { now, op, outcome } => {
                    if matches!(outcome, Outcome::Lost) && self.visit(state, depth + 1) {
                        return true;
                    }
                    let mut expected = machine.step(op, *now);
                    let matches = match outcome {
                        Outcome::Known { reply, connect } => {
                            if *connect {
                                if let Some(r) = &mut expected {
                                    wire::project_connect(r);
                                }
                            }
                            expected.as_ref() == Some(reply.as_ref())
                        }
                        Outcome::Lost => true,
                        Outcome::Silent => expected.is_none(),
                    };
                    if !matches {
                        self.reject(
                            depth,
                            format!("event {index}: expected {expected:?}, observed {outcome:?}"),
                        );
                    }
                    matches
                }
                Observation::Publication(effect) => {
                    let authorized = machine.observe(effect);
                    if !authorized {
                        self.reject(
                            depth,
                            format!("event {index}: no committed intent for {effect:?}"),
                        );
                    }
                    authorized
                }
            };
            if supported && self.visit(&next, depth + 1) {
                return true;
            }
            self.used[index] = false;
        }
        false
    }
}

impl Event {
    pub fn is_execute(&self, task: &str, version: i32) -> bool {
        matches!(&self.observation, Observation::Publication(Effect::Execute { id, version: v, .. }) if id == task && *v == version)
    }
}
