use super::*;

#[test]
fn stable_sections_keep_the_contract_order_and_skip_blanks() {
    let sections = StablePromptSections {
        system_prompt: "SYSTEM",
        custom_tool_guidance: "",
        skill_catalog_text: Some("SKILLS"),
        host_instructions: "HOST_COMPACTION_INSTRUCTIONS",
        model_prompt_overlay: Some("OVERLAY"),
    };
    let mut messages = Vec::new();
    append_stable_prompt_context(&sections, None, &mut messages);

    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0].content(), Some("SYSTEM"));
    assert_eq!(messages[1].content(), Some("SKILLS"));
    assert_eq!(messages[2].content(), Some("HOST_COMPACTION_INSTRUCTIONS"));
    assert_eq!(messages[3].content(), Some("OVERLAY"));
}

#[test]
fn project_context_follows_the_config_owned_prefix() {
    let sections = StablePromptSections {
        system_prompt: "SYSTEM",
        ..StablePromptSections::default()
    };
    let mut messages = Vec::new();
    append_stable_prompt_context(&sections, Some("PROJECT"), &mut messages);

    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1].content(), Some("PROJECT"));
}
