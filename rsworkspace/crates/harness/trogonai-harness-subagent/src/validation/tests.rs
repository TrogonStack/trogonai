use super::*;

#[test]
fn bounded_text_is_non_empty_short_enough_and_whole() {
    assert!(within_bounded_text("a", 1));
    assert!(!within_bounded_text("", 1));
    assert!(!within_bounded_text("ab", 1));
    assert!(!within_bounded_text("a\0b", 8));
    assert_eq!(
        validate_bounded_text("", 8, ValidationError::InvalidPrompt),
        Err(ValidationError::InvalidPrompt)
    );
    assert_eq!(
        validate_bounded_text("hello", 8, ValidationError::InvalidPrompt),
        Ok(())
    );
}

#[test]
fn an_id_that_could_name_somewhere_else_is_not_the_id_of_a_child() {
    assert_eq!(validate_id(".."), Err(ValidationError::InvalidId));
    assert_eq!(validate_id("../outside"), Err(ValidationError::InvalidId));
    assert_eq!(validate_id(""), Err(ValidationError::InvalidId));
    assert_eq!(validate_id("child-1").expect("an id is a name").as_str(), "child-1");
}

#[test]
fn a_persistent_agent_name_is_lowercase_and_bounded() {
    assert!(valid_agent_name("reviewer"));
    assert!(valid_agent_name("agent-1"));
    assert!(valid_agent_name("1agent"));
    assert!(!valid_agent_name(""));
    assert!(!valid_agent_name("Reviewer"));
    assert!(!valid_agent_name("_agent"));
    assert!(!valid_agent_name("agent!"));
    assert!(!valid_agent_name(&"a".repeat(MAX_AGENT_NAME_BYTES + 1)));
}

#[test]
fn persistent_instructions_may_be_empty_but_not_split_by_a_nul() {
    assert!(valid_instructions(""));
    assert!(valid_instructions("stay in the repo"));
    assert!(!valid_instructions("\0hidden"));
    assert!(!valid_instructions(&"i".repeat(MAX_INSTRUCTIONS_BYTES + 1)));
}

#[test]
fn a_model_is_bounded_by_this_domain_not_by_the_slug_alone() {
    assert_eq!(validate_model(""), Err(ValidationError::InvalidModel));
    assert_eq!(
        validate_model(&"m".repeat(MAX_MODEL_BYTES + 1)),
        Err(ValidationError::InvalidModel)
    );
    assert_eq!(
        validate_model("anthropic/claude-opus-5")
            .expect("a slug is a model")
            .as_str(),
        "anthropic/claude-opus-5"
    );
}
