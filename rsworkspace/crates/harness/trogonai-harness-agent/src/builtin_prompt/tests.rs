use super::*;

#[test]
fn the_sections_appear_in_the_order_the_contract_concatenates_them() {
    let prompt = gateway_system_prompt();
    let mut cursor = 0usize;
    for section in [
        IDENTITY_SECTION,
        WORKSPACE_SECTION,
        SOURCE_ROUTING_SECTION,
        INTERACTION_SECTION,
        SAFETY_SECTION,
        TOOLS_AND_VERIFICATION_SECTION,
    ] {
        let at = prompt[cursor..].find(section).expect("every section is in the prompt");
        cursor += at + section.len();
    }
    assert_eq!(cursor, prompt.len());
}

#[test]
fn each_section_opens_its_own_heading_and_nothing_else() {
    for section in [
        IDENTITY_SECTION,
        WORKSPACE_SECTION,
        SOURCE_ROUTING_SECTION,
        INTERACTION_SECTION,
        SAFETY_SECTION,
        TOOLS_AND_VERIFICATION_SECTION,
    ] {
        assert!(section.starts_with("# "), "{section}");
        assert_eq!(section.matches("\n# ").count(), 0, "{section}");
    }
}

#[test]
fn the_prompt_does_not_end_in_blank_space() {
    let prompt = gateway_system_prompt();
    assert!(!prompt.ends_with('\n'), "the last section is unterminated");
}

#[test]
fn the_policy_carries_the_prompt_and_no_overlay() {
    let policy = policy();
    assert_eq!(policy.system_prompt(), gateway_system_prompt());
    assert!(policy.model_prompt_overlay("anything").is_none());
}

#[test]
fn the_policy_attaches_test_integrity_guidance_to_each_turn_not_to_the_system_prompt() {
    let policy = policy();
    assert_eq!(policy.turn_guidance(), TURN_GUIDANCE);
    assert!(!policy.system_prompt().contains(TURN_GUIDANCE));
    assert!(TURN_GUIDANCE.contains("not permission to change them"));
    assert!(TURN_GUIDANCE.contains("name the test and the contradiction"));
}

#[test]
fn assembled_interaction_guidance_keeps_simple_answers_plain_and_formats_useful_content() {
    let prompt = gateway_system_prompt();
    assert!(prompt.contains("Keep simple answers as plain text"));
    assert!(prompt.contains("concise GitHub-flavored Markdown when it makes a response easier to scan"));
    assert!(prompt.contains("inline code for commands and identifiers"));
    assert!(prompt.contains("tables for compact side-by-side comparisons"));
    assert!(prompt.contains("avoid emphasis in table cells"));
    assert!(prompt.contains("Avoid unnecessary headings, emphasis, or code fences"));
    assert!(!prompt.contains("use markdown unless requested"));
}

#[test]
fn independent_tool_calls_are_grouped_by_the_default_prompt() {
    assert!(
        gateway_system_prompt()
            .contains("When several tool calls do not depend on each other, make them together in one step")
    );
}
