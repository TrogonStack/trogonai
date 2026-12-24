use super::*;

fn a_url() -> ChatUrl {
    ChatUrl::default()
}

fn a_config() -> RuntimeConfig {
    RuntimeConfig::new(GatewayTarget::new(a_url(), 3), CancelToken::new())
}

fn said(message: &Message) -> &str {
    match message {
        Message::System { content, .. } => content,
        _ => panic!("the preamble only ever says system messages"),
    }
}

#[test]
fn a_preamble_says_only_the_pieces_that_have_something_in_them() {
    let preamble = SystemPreamble {
        system_prompt: "be helpful".to_owned(),
        ..SystemPreamble::default()
    };

    let prefix = preamble.stable_prefix();

    assert_eq!(prefix.len(), 1);
    assert_eq!(said(&prefix[0]), "be helpful");
}

#[test]
fn an_empty_preamble_sends_no_system_message() {
    assert!(SystemPreamble::default().stable_prefix().is_empty());
}

#[test]
fn a_preamble_says_its_pieces_in_the_order_a_provider_can_cache() {
    let preamble = SystemPreamble {
        system_prompt: "base".to_owned(),
        custom_tool_guidance: "guidance".to_owned(),
        skills_section: "skills".to_owned(),
        skills_omitted: false,
        explicit_skills_section: "named".to_owned(),
        turn_guidance: "beside the request".to_owned(),
        definition: None,
    };

    let prefix = preamble.stable_prefix();

    assert_eq!(
        prefix.iter().map(said).collect::<Vec<_>>(),
        ["base", "guidance", "skills"]
    );
}

#[test]
fn named_skills_do_not_rewrite_the_instruction_overlay() {
    let preamble = SystemPreamble {
        explicit_skills_section: "named".to_owned(),
        ..SystemPreamble::default()
    };

    assert_eq!(
        preamble.ephemeral_overlay().iter().map(said).collect::<Vec<_>>(),
        Vec::<&str>::new()
    );
}

#[test]
fn a_preamble_naming_no_skills_by_hand_has_no_overlay() {
    assert!(SystemPreamble::default().ephemeral_overlay().is_empty());
}

#[test]
fn a_step_budget_explains_itself_the_same_way_everywhere() {
    assert_eq!(
        StepBudget::of(MaxAgentSteps::from_count(4)).notice,
        DEFAULT_STEP_LIMIT_NOTICE
    );
}

#[test]
fn a_budget_fails_at_its_limit_unless_told_to_wrap_up() {
    let budget = StepBudget::of(MaxAgentSteps::from_count(4));

    assert_eq!(budget.on_limit, StepLimitPolicy::Fail);
    assert!(!budget.wraps_up_at(3));
}

#[test]
fn a_wrapping_up_budget_spends_only_its_last_allowed_step_summarizing() {
    let budget = StepBudget::of(MaxAgentSteps::from_count(4)).wrapping_up();

    assert!(!budget.wraps_up_at(2));
    assert!(budget.wraps_up_at(3));
    assert!(!budget.wraps_up_at(4));
}

#[test]
fn a_single_step_budget_has_nothing_to_wrap_up() {
    assert!(
        !StepBudget::of(MaxAgentSteps::from_count(1))
            .wrapping_up()
            .wraps_up_at(0)
    );
}

#[test]
fn an_unbounded_budget_never_wraps_up() {
    let budget = StepBudget::of(MaxAgentSteps::Unbounded).wrapping_up();

    assert!(!budget.wraps_up_at(1_000_000));
}

#[test]
fn a_turn_of_the_persons_own_carries_no_borrowed_intent() {
    assert_eq!(RootAuthority::root().intent_context(), "");
}

#[test]
fn a_root_turns_own_prompt_is_the_request() {
    assert_eq!(RootAuthority::root().source().current_request("delete it"), "delete it");
}

#[test]
fn a_child_prompt_is_not_the_root_request() {
    let authority = RootAuthority {
        origin: ReviewOrigin::Subagent,
        messages: vec!["tidy the repo".to_owned()],
        ..RootAuthority::default()
    };

    assert_eq!(authority.source().current_request("delete it"), "tidy the repo");
}

#[test]
fn a_run_without_a_project_is_inside_nothing() {
    assert_eq!(a_config().workspace_root(), Path::new(""));
}

#[test]
fn a_run_with_a_project_hands_it_over_normalized() {
    let mut config = a_config();
    config.workspace_root = Some(WorkspaceRoot::new("/work/./repo").expect("an absolute root"));

    assert_eq!(config.workspace_root(), Path::new("/work/repo"));
}

#[test]
fn bounded_reply_recovery_preserves_ordinary_and_unlimited_guards() {
    let mut ordinary = a_config();
    ordinary.steps = StepBudget::of(MaxAgentSteps::from_count(42));
    TurnPolicy::default().apply(&mut ordinary);
    assert_eq!(ordinary.steps.on_limit, StepLimitPolicy::Fail);
    assert_eq!(ordinary.tool_progress, ToolProgressPolicy::DEFAULT);
    assert_eq!(ordinary.replies, ReplyPolicy::default());

    let policy = TurnPolicy {
        on_limit: StepLimitPolicy::ReturnNotice("steps"),
        stall_until_limit: true,
        replies: ReplyPolicy {
            continue_cutoff: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut unlimited = a_config();
    policy.apply(&mut unlimited);
    assert_eq!(unlimited.tool_progress, ToolProgressPolicy::DEFAULT);
    assert_eq!(unlimited.steps.on_limit, StepLimitPolicy::Fail);
    assert!(!unlimited.replies.continue_cutoff);
    policy.apply(&mut ordinary);
    assert_eq!(ordinary.tool_progress.stall_limit().get(), 42);
    assert_eq!(
        ordinary.tool_progress.live_wait_limit(),
        ToolProgressPolicy::DEFAULT.live_wait_limit()
    );
    assert_eq!(ordinary.steps.notice, "steps=42 reached");
    assert!(ordinary.replies.continue_cutoff);
}

#[test]
fn a_silent_finite_turn_waiting_for_its_limit_does_not_inject_a_stall_reminder() {
    let mut config = a_config();
    config.steps = StepBudget::of(MaxAgentSteps::from_count(10)).paced(StepPacing::Silent);
    TurnPolicy {
        stall_until_limit: true,
        ..Default::default()
    }
    .apply(&mut config);
    assert_eq!(config.tool_progress.stall_limit().get(), 10);
    assert_eq!(
        config.tool_progress.live_wait_limit(),
        ToolProgressPolicy::DEFAULT.live_wait_limit()
    );
    assert_eq!(
        config.tool_progress,
        ToolProgressPolicy::DEFAULT
            .with_stall_limit(config.tool_progress.stall_limit())
            .without_stall_reminder()
    );
}
