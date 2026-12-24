use super::*;
use crate::name::SubagentName;
use trogonai_harness_types::config::EffortName;

fn persisted() -> DurableSessionPreferences {
    DurableSessionPreferences::new(ModelId::new("anthropic/claude-opus-4").expect("a model id"))
}

#[test]
fn a_childs_own_configuration_overrides_the_sessions_defaults() {
    let mut configuration = Configuration::new(SubagentName::new("child").expect("a name"));
    configuration.model = Some(ModelId::new("anthropic/claude-haiku-4").expect("a model id"));
    configuration.effort = Some(ReasoningEffort::Named(EffortName::new("high").expect("an effort name")));
    let preferences = resolve_turn_preferences(&configuration, &persisted());
    assert_eq!(
        preferences.model,
        ModelId::new("anthropic/claude-haiku-4").expect("a model id")
    );
    assert_eq!(
        preferences.effort,
        ReasoningEffort::Named(EffortName::new("high").expect("an effort name"))
    );
}

#[test]
fn a_turn_falls_back_to_the_sessions_durable_preferences() {
    let configuration = Configuration::new(SubagentName::new("child").expect("a name"));
    let preferences = resolve_turn_preferences(&configuration, &persisted());
    assert_eq!(preferences.model, persisted().model);
    assert_eq!(preferences.effort, persisted().effort);
}
