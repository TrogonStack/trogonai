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
fn the_policy_carries_the_prompt() {
    let policy = policy();
    assert_eq!(policy.shared().system_prompt(), gateway_system_prompt());
}

#[test]
fn the_policy_attaches_test_integrity_guidance_to_each_turn_not_to_the_system_prompt() {
    let policy = policy();
    assert_eq!(policy.shared().turn_guidance(), TURN_GUIDANCE);
    assert!(!policy.shared().system_prompt().contains(TURN_GUIDANCE));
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

#[test]
fn the_builtin_definition_joins_to_the_same_bytes_as_the_sections_back_to_back() {
    let concatenated = [
        IDENTITY_SECTION,
        WORKSPACE_SECTION,
        SOURCE_ROUTING_SECTION,
        INTERACTION_SECTION,
        SAFETY_SECTION,
        TOOLS_AND_VERIFICATION_SECTION,
    ]
    .concat();
    assert_eq!(AgentDefinition::builtin().system_prompt(), concatenated);
    assert_eq!(
        AgentDefinition::builtin().policy().shared().turn_guidance(),
        TURN_GUIDANCE
    );
}

#[test]
fn every_part_has_a_distinct_host_name_made_of_lowercase_words() {
    let mut names: Vec<&str> = DefinitionPart::ALL.iter().map(|part| part.name()).collect();
    for name in &names {
        assert!(
            name.bytes().all(|byte| byte.is_ascii_lowercase() || byte == b'-'),
            "{name}"
        );
    }
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), DefinitionPart::ALL.len());
}

#[test]
fn a_replaced_section_takes_its_place_and_a_trailing_newline_joins_like_a_builtin_one() {
    let definition =
        AgentDefinition::builtin().with_part(DefinitionPart::ToolsAndVerification, "# Tools\n\n- Run the tests.\n");
    let prompt = definition.system_prompt();
    assert!(prompt.starts_with(IDENTITY_SECTION));
    assert!(prompt.ends_with(&format!("{SAFETY_SECTION}# Tools\n\n- Run the tests.")));
    assert!(!prompt.contains(TOOLS_AND_VERIFICATION_SECTION));
}

#[test]
fn a_blank_part_is_dropped_without_leaving_a_gap() {
    let definition = AgentDefinition::builtin()
        .with_part(DefinitionPart::SourceRouting, "\n")
        .with_part(DefinitionPart::TurnGuidance, "");
    let prompt = definition.system_prompt();
    assert!(prompt.contains(&format!("{WORKSPACE_SECTION}{INTERACTION_SECTION}")));
    assert!(!prompt.contains("# Source routing"));
    assert_eq!(definition.policy().shared().turn_guidance(), "");
}

#[test]
fn replaced_turn_guidance_stays_out_of_the_system_prompt() {
    let policy = AgentDefinition::builtin()
        .with_part(DefinitionPart::TurnGuidance, "Keep tests as they are.\n")
        .policy();
    assert_eq!(policy.shared().turn_guidance(), "Keep tests as they are.");
    assert_eq!(policy.shared().system_prompt(), gateway_system_prompt());
}

#[test]
fn each_part_indexes_the_slot_its_position_in_all_names() {
    for (position, part) in DefinitionPart::ALL.into_iter().enumerate() {
        assert_eq!(part as usize, position, "{part:?}");
    }
}

#[test]
fn every_part_is_found_by_its_own_name_and_nothing_else_is() {
    for part in DefinitionPart::ALL {
        assert_eq!(DefinitionPart::from_name(part.name()), Some(part));
    }
    assert_eq!(DefinitionPart::from_name("Identity"), None);
}

#[test]
fn an_empty_definition_gives_no_prompt_and_no_turn_guidance() {
    let policy = AgentDefinition::empty().policy();
    assert_eq!(policy.shared().system_prompt(), "");
    assert_eq!(policy.shared().turn_guidance(), "");
}

#[test]
fn a_verbatim_prompt_preserves_its_terminator_independently_of_turn_guidance() {
    let text = "first line\nsecond line\n";
    let definition =
        AgentDefinition::verbatim_system_prompt(text).with_part(DefinitionPart::TurnGuidance, "guidance\n");
    assert_eq!(definition.system_prompt(), text);
    assert_eq!(definition.policy().shared().system_prompt(), text);
    assert_eq!(definition.policy().shared().turn_guidance(), "guidance");
    let edited = definition.with_part(DefinitionPart::Identity, "replacement\n");
    assert_eq!(edited.system_prompt(), "replacement");
}
