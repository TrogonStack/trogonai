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
    let issued = PrimaryTurns::from_starts(std::slice::from_ref(&original), "openai/pinned", |_| Some([1; 32]));
    assert_eq!(issued.resolve("turn"), Some(id));
    assert_eq!(issued.resolve("missing"), None);
    assert!(issued.matches_prompt(id, [1; 32]));
    assert!(!issued.matches_prompt(id, [2; 32]));
    let missing = PrimaryTurns::from_starts(std::slice::from_ref(&original), "openai/pinned", |_| None);
    assert_eq!(missing.resolve("turn"), None);
    let changed = PrimaryTurns::from_starts(std::slice::from_ref(&original), "openai/pinned", |_| Some([2; 32]));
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
        let current = PrimaryTurns::from_starts(&[changed], "openai/pinned", |_| Some([1; 32]));
        assert_eq!(current.resolve("turn"), None);
        assert!(!issued.retained(id, &current));
    }
    let mut another = start();
    another.turn_id = "another".into();
    let current = PrimaryTurns::from_starts(&[original.clone(), another], "openai/pinned", |_| Some([1; 32]));
    assert!(issued.retained(id, &current));
    let ambiguous = PrimaryTurns::from_starts(&[original, start()], "openai/pinned", |_| Some([1; 32]));
    assert!(!issued.retained(id, &ambiguous));
    assert_eq!(ambiguous.resolve("turn"), None);
}
