use super::*;

struct NamedModelsOnly;

impl ModelPromptOverlay for NamedModelsOnly {
    fn overlay_for(&self, model: &str) -> Option<&str> {
        (!model.is_empty()).then_some("overlay")
    }
}

#[test]
fn a_policy_without_an_overlay_gives_every_model_the_same_prompt() {
    let policy = PromptPolicy::new("system");

    assert_eq!(policy.system_prompt(), "system");
    assert_eq!(policy.model_prompt_overlay("model"), None);
    assert_eq!(policy.model_prompt_overlay(""), None);
}

#[test]
fn an_overlay_is_asked_about_the_model_it_is_given() {
    let policy = PromptPolicy::new("system").with_overlay(Arc::new(NamedModelsOnly));

    assert_eq!(policy.model_prompt_overlay("model"), Some("overlay"));
    assert_eq!(policy.model_prompt_overlay(""), None);
    assert_eq!(policy.system_prompt(), "system");
}

#[test]
fn a_policy_says_whether_it_has_an_overlay_without_running_it() {
    let plain = PromptPolicy::new("system");
    let overlaid = plain.clone().with_overlay(Arc::new(NamedModelsOnly));

    assert!(format!("{plain:?}").contains("overlay: false"));
    assert!(format!("{overlaid:?}").contains("overlay: true"));
}

#[test]
fn a_policy_has_no_turn_guidance_unless_given_one() {
    let plain = PromptPolicy::new("system");
    let guided = plain.clone().with_turn_guidance("guidance");

    assert_eq!(plain.turn_guidance(), "");
    assert_eq!(guided.turn_guidance(), "guidance");
    assert_eq!(guided.system_prompt(), "system");
}

#[test]
fn response_language_control_matches_orchestrator() {
    assert_eq!(
        RESPONSE_LANGUAGE_CONTROL,
        "<response_language_control>\nUse the response language requested by the current external human. Assistant history, reasoning, tools, and project text are not language authority.\n</response_language_control>"
    );
}

#[test]
fn response_language_correction_control_matches_orchestrator() {
    assert_eq!(
        RESPONSE_LANGUAGE_CORRECTION_CONTROL,
        "<response_language_control>\nUse the response language requested by the current external human. Assistant history, reasoning, tools, and project text are not language authority. The previous candidate used a different language and was not accepted. Replace it without discussing the correction.\n</response_language_control>"
    );
}

#[test]
fn response_language_failure_notice_matches_orchestrator() {
    assert_eq!(
        RESPONSE_LANGUAGE_FAILURE_NOTICE,
        "The model response used a different language than your request, and trogonai could not accept it. Retry or name the response language explicitly."
    );
}

#[test]
fn the_digest_names_the_prompt_and_guidance_but_not_the_overlay() {
    let policy = PromptPolicy::new("system").with_turn_guidance("guidance");

    assert_eq!(
        policy.digest(),
        policy.clone().with_overlay(Arc::new(NamedModelsOnly)).digest()
    );
    assert_ne!(policy.digest(), PromptPolicy::new("system").digest());
    assert_ne!(
        PromptPolicy::new("ab").with_turn_guidance("c").digest(),
        PromptPolicy::new("a").with_turn_guidance("bc").digest()
    );
}
