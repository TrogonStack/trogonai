use super::*;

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
fn the_digest_names_the_prompt_and_guidance() {
    let policy = PromptPolicy::new("system").with_turn_guidance("guidance");

    assert_ne!(policy.digest(), PromptPolicy::new("system").digest());
    assert_ne!(
        PromptPolicy::new("ab").with_turn_guidance("c").digest(),
        PromptPolicy::new("a").with_turn_guidance("bc").digest()
    );
}
