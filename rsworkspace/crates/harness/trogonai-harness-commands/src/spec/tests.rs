use super::*;
use crate::fixture::{slash_registry, top_level_registry};

#[test]
fn top_level_matcher_recognizes_aliases() {
    let registry = top_level_registry();
    assert!(registry.matches("help", TopLevelKind::Help));
    assert!(registry.matches("--help", TopLevelKind::Help));
    assert!(registry.matches("-h", TopLevelKind::Help));
    assert!(!registry.matches("wat", TopLevelKind::Help));
}

#[test]
fn top_level_kind_comes_back_from_either_token() {
    let registry = top_level_registry();
    assert_eq!(registry.kind_from_token("credits"), Some(TopLevelKind::Credits));
    assert_eq!(registry.kind_from_token("balance"), Some(TopLevelKind::Credits));
    assert_eq!(registry.kind_from_token("nope"), None);
}

#[test]
fn top_level_registry_answers_none_for_a_command_it_does_not_have() {
    let registry = top_level_registry();
    assert_eq!(registry.usage(TopLevelKind::Ask), Some("ask <prompt>"));
    assert!(registry.spec(TopLevelKind::Replay).is_none());
    assert_eq!(registry.usage(TopLevelKind::Replay), None);
    assert!(!registry.matches("replay", TopLevelKind::Replay));
}

#[test]
fn top_level_specs_keep_unique_tokens_and_aliases() {
    let registry = top_level_registry();
    let mut seen = Vec::new();
    for spec in registry.specs {
        seen.push(spec.token);
        seen.extend_from_slice(spec.aliases);
    }
    let count = seen.len();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), count);
}

#[test]
fn slash_prefix_matcher_recognizes_aliases_and_whitespace_boundaries() {
    let registry = slash_registry();
    assert_eq!(
        registry.matched_prefix("/image screenshot.png", SlashKind::Image),
        Some("/image")
    );
    assert_eq!(
        registry.matched_prefix("/img screenshot.png", SlashKind::Image),
        Some("/img")
    );
    assert_eq!(registry.matched_prefix("/imagesx", SlashKind::Images), None);
}

#[test]
fn slash_prefix_matcher_accepts_tab_boundary_and_rejects_newline_boundary() {
    let registry = slash_registry();
    assert_eq!(
        registry.matched_prefix("/model\tclaude", SlashKind::Model),
        Some("/model")
    );
    assert_eq!(registry.matched_prefix("/model\nclaude", SlashKind::Model), None);
}

#[test]
fn slash_registry_resolves_primary_commands_and_aliases() {
    let registry = slash_registry();
    assert_eq!(registry.lookup("/quit").map(|spec| spec.kind), Some(SlashKind::Quit));
    assert_eq!(registry.lookup("/exit").map(|spec| spec.kind), Some(SlashKind::Quit));
    assert_eq!(registry.match_exact("/exit").map(|found| found.token), Some("/exit"));
    assert!(registry.lookup("/nope").is_none());
    assert!(registry.matches_exact("/models", SlashKind::Models));
    assert!(!registry.matches_exact("/models", SlashKind::Model));
}

#[test]
fn slash_specs_keep_unique_commands_and_aliases() {
    let registry = slash_registry();
    let mut seen = Vec::new();
    for spec in registry.commands() {
        seen.push(spec.command);
        seen.extend_from_slice(spec.aliases);
    }
    let count = seen.len();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), count);
}

#[test]
fn completion_command_matcher_returns_primary_or_alias() {
    let registry = slash_registry();
    let image = registry.spec(SlashKind::Image).expect("the fixture lists /image");
    assert_eq!(image.matched_completion_command("/im"), Some("/image"));
    assert_eq!(image.matched_completion_command("/img"), Some("/img"));
    assert_eq!(image.matched_completion_command("/"), Some("/image"));
    assert_eq!(image.matched_completion_command("/zz"), None);

    let skills = registry.spec(SlashKind::Skills).expect("the fixture lists /skills");
    assert_eq!(skills.matched_completion_command("/plug"), None);
    assert_eq!(skills.matched_completion_command("/sk"), Some("/skills"));
}

#[test]
fn help_entry_summary_names_either_a_command_or_its_own_line() {
    let entry = TopLevelHelpEntry::command(TopLevelKind::Ask, "ask <prompt>");
    assert_eq!(entry.kind(), Some(TopLevelKind::Ask));

    let line = TopLevelHelpEntry::line("resume [last|<id>]", "Carry on where you left off.");
    assert_eq!(line.kind(), None);
    assert_eq!(line.summary, HelpEntrySummary::Line("Carry on where you left off."));
}

#[test]
fn child_chat_keeps_only_the_commands_it_can_answer() {
    let child = child_chat_slash_commands(slash_registry());
    let kinds: Vec<SlashKind> = child.iter().map(|spec| spec.kind).collect();
    assert_eq!(kinds, vec![SlashKind::Quit, SlashKind::Models, SlashKind::Skills]);
}

#[test]
fn mcp_auth_usage_matches_the_cli_surface() {
    assert_eq!(MCP_AUTH_USAGE, "mcp auth NAME");
}

#[test]
fn category_labels_are_distinct() {
    let mut labels: Vec<&str> = SlashPresentationCategory::ALL
        .iter()
        .map(|category| category.label())
        .collect();
    assert_eq!(labels.len(), 11);
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(labels.len(), 11);
}
