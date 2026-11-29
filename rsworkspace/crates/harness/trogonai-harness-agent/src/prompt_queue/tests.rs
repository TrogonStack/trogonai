use super::*;

fn skill(name: &str, path: &str) -> SkillBinding {
    SkillBinding::new(SkillName::new(name).expect("a name a skill directory could have"), path)
}

fn mention(start: usize, end: usize, name: &str, path: &str) -> SkillDisplaySpan {
    SkillDisplaySpan::new(Span::new(start, end).expect("a forward range"), skill(name, path))
}

#[test]
fn a_turn_nobody_configured_shows_the_model_the_default_amount_of_output() {
    let settings = AgentTurnSettings::default();

    assert_eq!(settings.result_limit, OutputLimit::DEFAULT);
    assert_eq!(settings.first_call_tool_choice, ToolChoice::Auto);
    assert!(!settings.fast_mode);
    assert_eq!(settings.effort, ReasoningEffort::Auto);
}

#[test]
fn a_skill_mentioned_twice_is_bound_once() {
    let spans = vec![
        mention(0, 8, "review", "/skills/review"),
        mention(9, 15, "ship", "/skills/ship"),
        mention(16, 24, "review", "/skills/review"),
    ];

    let bindings = skill_bindings_from_display_spans(&spans);

    assert_eq!(
        bindings,
        vec![skill("review", "/skills/review"), skill("ship", "/skills/ship")]
    );
}

#[test]
fn two_skills_that_share_a_name_under_different_roots_are_both_bound() {
    let spans = vec![
        mention(0, 8, "review", "/global/review"),
        mention(9, 17, "review", "/workspace/review"),
    ];

    let bindings = skill_bindings_from_display_spans(&spans);

    assert_eq!(bindings.len(), 2);
    assert_eq!(bindings[0].path(), Path::new("/global/review"));
    assert_eq!(bindings[1].path(), Path::new("/workspace/review"));
}

#[test]
fn mentioning_nothing_binds_nothing() {
    assert!(skill_bindings_from_display_spans(&[]).is_empty());
}

#[test]
fn a_draft_with_nothing_to_restore_is_reviewed_as_what_the_model_would_see() {
    let draft = QueuedPromptDraft {
        turn_id: TurnId::new(4),
        prompt: "explain this".to_owned(),
        images: Vec::new(),
        skill_display_spans: vec![mention(0, 7, "explain", "/skills/explain")],
        review_draft: None,
    };

    assert_eq!(draft.review_input(), "explain this");
    assert_eq!(draft.review_skill_display_spans().len(), 1);
    assert_eq!(
        draft.review_skill_display_spans()[0].binding.path(),
        Path::new("/skills/explain")
    );
}

#[test]
fn a_draft_whose_text_was_expanded_is_reviewed_as_what_was_typed() {
    let draft = QueuedPromptDraft {
        turn_id: TurnId::new(4),
        prompt: "explain this\n<the whole file>".to_owned(),
        images: Vec::new(),
        skill_display_spans: vec![mention(0, 7, "explain", "/skills/explain")],
        review_draft: Some(QueueReviewDraft {
            input: "explain this\n[#1 pasted]".to_owned(),
            skill_display_spans: vec![mention(0, 7, "explain", "/skills/explain")],
            ..QueueReviewDraft::default()
        }),
    };

    assert_eq!(draft.review_input(), "explain this\n[#1 pasted]");
    assert_eq!(draft.review_skill_display_spans().len(), 1);
}

#[test]
fn a_mention_says_where_it_came_from_and_what_it_takes_with_it() {
    let plain = mention(0, 8, "review", "/skills/review");
    let dressed = mention(0, 8, "review", "/skills/review")
        .from_source(SkillSource::WorkspaceShared)
        .owning_trailing_separator();

    assert_eq!(plain.display_source, None);
    assert!(!plain.owns_trailing_separator);
    assert_eq!(dressed.display_source, Some(SkillSource::WorkspaceShared));
    assert!(dressed.owns_trailing_separator);
    assert_eq!(dressed.span.start(), 0);
    assert_eq!(dressed.span.end(), 8);
}

#[test]
fn an_empty_queue_is_neither_full_nor_held() {
    let preview = QueuePreview::default();

    assert_eq!(preview.count, 0);
    assert!(!preview.paused);
}
