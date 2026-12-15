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
        model: &str,
        prompt: impl Fn(&str) -> Option<[u8; 32]>,
    ) -> Self {
        let expected = format!("openai/{model}");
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
mod tests {
    use super::*;

    fn start() -> AssistantMessageStarted {
        AssistantMessageStarted {
            message_id: Uuid::new_v4().to_string(),
            session_id: "session".into(),
            turn_id: "turn".into(),
            model: "openai/pinned".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_turn_requires_one_canonical_generation_with_the_exact_model_and_defaults() {
        let original = start();
        let id = Uuid::parse_str(&original.message_id).unwrap();
        let issued = PrimaryTurns::from_starts(std::slice::from_ref(&original), "pinned", |_| Some([1; 32]));
        assert_eq!(issued.resolve("turn"), Some(id));
        assert_eq!(issued.resolve("missing"), None);
        assert!(issued.matches_prompt(id, [1; 32]));
        assert!(!issued.matches_prompt(id, [2; 32]));
        let missing = PrimaryTurns::from_starts(std::slice::from_ref(&original), "pinned", |_| None);
        assert_eq!(missing.resolve("turn"), None);
        let changed = PrimaryTurns::from_starts(std::slice::from_ref(&original), "pinned", |_| Some([2; 32]));
        assert!(!issued.retained(id, &changed));
        for mutation in 0..6 {
            let mut changed = original.clone();
            match mutation {
                0 => changed.message_id = Uuid::nil().to_string(),
                1 => changed.message_id = id.simple().to_string(),
                2 => changed.model = "openai/other".into(),
                3 => changed.settings.get_or_insert_default().max_output_tokens = Some(1),
                4 => changed.turn_id = "different".into(),
                _ => changed.message_id = "invalid".into(),
            }
            let current = PrimaryTurns::from_starts(&[changed], "pinned", |_| Some([1; 32]));
            assert_eq!(current.resolve("turn"), None);
            assert!(!issued.retained(id, &current));
        }
        let mut another = start();
        another.turn_id = "another".into();
        let current = PrimaryTurns::from_starts(&[original.clone(), another], "pinned", |_| Some([1; 32]));
        assert!(issued.retained(id, &current));
        let ambiguous = PrimaryTurns::from_starts(&[original, start()], "pinned", |_| Some([1; 32]));
        assert!(!issued.retained(id, &ambiguous));
        assert_eq!(ambiguous.resolve("turn"), None);
    }
}
