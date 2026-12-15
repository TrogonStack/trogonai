//! The single-prompt driver cannot choose between generations in a tool loop.
use std::collections::BTreeMap;

use trogon_session_store::wire::AssistantMessageStarted;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Generation {
    id: Uuid,
    prompt: [u8; 32],
}

pub(super) struct PrimaryTurns(BTreeMap<String, Option<Generation>>);

impl PrimaryTurns {
    pub(super) fn from_starts<'a>(
        starts: impl IntoIterator<Item = &'a AssistantMessageStarted>,
        expected: &str,
        prompt: impl Fn(&str) -> Option<[u8; 32]>,
    ) -> Self {
        let mut turns = BTreeMap::new();
        for start in starts {
            let id = Uuid::parse_str(&start.message_id).ok().filter(|id| {
                !id.is_nil()
                    && id.to_string() == start.message_id
                    && start.model == expected
                    && !start.settings.is_set()
            });
            let generation = id
                .zip(prompt(&start.turn_id))
                .map(|(id, prompt)| Generation { id, prompt });
            turns
                .entry(start.turn_id.clone())
                .and_modify(|slot| *slot = None)
                .or_insert(generation);
        }
        Self(turns)
    }

    pub(super) fn resolve(&self, turn: &str) -> Option<Uuid> {
        self.0.get(turn).copied().flatten().map(|generation| generation.id)
    }

    pub(super) fn prompt(&self, turn: &str) -> Option<[u8; 32]> {
        self.0.get(turn).copied().flatten().map(|generation| generation.prompt)
    }

    pub(super) fn matches_prompt(&self, id: Uuid, prompt: [u8; 32]) -> bool {
        self.0
            .values()
            .flatten()
            .any(|generation| generation.id == id && generation.prompt == prompt)
    }

    pub(super) fn retained(&self, id: Uuid, current: &Self) -> bool {
        self.0.iter().any(|(turn, recorded)| {
            recorded.is_some_and(|generation| generation.id == id) && current.0.get(turn) == Some(recorded)
        })
    }
}

#[cfg(test)]
mod tests;
