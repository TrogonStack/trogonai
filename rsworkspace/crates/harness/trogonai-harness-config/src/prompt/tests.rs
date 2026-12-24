use super::*;

#[test]
fn a_policy_has_no_turn_guidance_unless_given_one() {
    let plain = PromptPolicy::new("system");
    let guided = plain.clone().with_turn_guidance("guidance");

    assert_eq!(plain.shared().turn_guidance(), "");
    assert_eq!(guided.shared().turn_guidance(), "guidance");
    assert_eq!(guided.shared().system_prompt(), "system");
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

    assert_ne!(policy.shared().digest(), PromptPolicy::new("system").shared().digest());
    assert_ne!(
        PromptPolicy::new("ab").with_turn_guidance("c").shared().digest(),
        PromptPolicy::new("a").with_turn_guidance("bc").shared().digest()
    );
}

#[test]
fn a_blank_finish_review_asks_for_none_and_any_review_changes_the_digest() {
    let blank = PromptPolicy::new("system").with_finish_review("");
    let review = PromptPolicy::new("system").with_finish_review("check it");

    assert_eq!(blank.shared().finish_review(), None);
    assert_eq!(review.shared().finish_review(), Some("check it"));
    assert_ne!(review.shared().digest(), blank.shared().digest());
}

fn model(slug: &str) -> ModelId {
    ModelId::new(slug).expect("valid model id")
}

fn scoped() -> PromptPolicy {
    PromptPolicy::new("base")
        .with_turn_guidance("base guidance")
        .with_variant(
            PromptScope::Family(ModelFamily::Anthropic),
            PromptPolicy::new("family").with_turn_guidance("family guidance"),
        )
        .with_variant(
            PromptScope::Model(model("anthropic/claude-opus-5-5")),
            PromptPolicy::new("model"),
        )
}

#[test]
fn a_turn_runs_under_its_model_variant_before_its_family_variant() {
    let policy = scoped();

    let exact = policy.for_route(&ProviderId::Gateway, &model("anthropic/claude-opus-5-5"));
    let family = policy.for_route(&ProviderId::Gateway, &model("anthropic/claude-haiku-5-5"));
    let other = policy.for_route(&ProviderId::Gateway, &model("local-small-model"));

    assert_eq!(exact.system_prompt(), "model");
    assert_eq!(exact.turn_guidance(), "");
    assert_eq!(family.system_prompt(), "family");
    assert_eq!(family.turn_guidance(), "family guidance");
    assert_eq!(other.system_prompt(), "base");
    assert_eq!(other.turn_guidance(), "base guidance");
}

#[test]
fn a_resolved_prompt_digests_its_own_text() {
    let policy = scoped();

    let other = policy.for_route(&ProviderId::Gateway, &model("local-small-model"));
    let family = policy.for_route(&ProviderId::Gateway, &model("anthropic/claude-haiku-5-5"));

    assert_eq!(
        other.digest(),
        PromptPolicy::new("base")
            .with_turn_guidance("base guidance")
            .shared()
            .digest()
    );
    assert_ne!(family.digest(), other.digest());
}

#[test]
fn the_route_decides_the_family_when_the_model_names_none() {
    let policy = scoped();
    let route = ProviderId::parse("anthropic-direct").expect("valid configured id");

    assert_eq!(
        policy.for_route(&route, &model("house-model")).system_prompt(),
        "family"
    );
}

#[test]
fn a_later_variant_for_the_same_scope_replaces_the_earlier_one() {
    let policy = scoped().with_variant(
        PromptScope::Family(ModelFamily::Anthropic),
        PromptPolicy::new("newer family"),
    );

    let family = policy.for_route(&ProviderId::Gateway, &model("anthropic/claude-haiku-5-5"));

    assert_eq!(family.system_prompt(), "newer family");
    assert_eq!(policy.variants.len(), 2);
}
