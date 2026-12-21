use super::{SLASH_REGISTRY, SLASH_SPECS, TOP_LEVEL_REGISTRY, TOP_LEVEL_SPECS};
use crate::completion::{nth_slash_completion, nth_slash_completion_description};
use crate::help::render_slash_help;
use crate::router::{ParsedCommand, parse};
use crate::spec::{HelpEntrySummary, SlashKind, TopLevelKind};

#[test]
fn fork_is_a_listed_session_command_that_takes_no_payload() {
    assert_eq!(parse(SLASH_REGISTRY, "/fork"), ParsedCommand::ForkSession);
    assert_eq!(parse(SLASH_REGISTRY, "/fork 2"), ParsedCommand::Unknown);
    assert!(
        SLASH_SPECS
            .iter()
            .any(|spec| spec.kind == SlashKind::ForkSession && spec.catalog.is_some())
    );
}

#[test]
fn the_shipped_slash_commands_stay_in_the_order_a_person_browses_them_in() {
    let commands: Vec<&str> = SLASH_SPECS.iter().map(|spec| spec.command).collect();
    assert_eq!(
        commands,
        vec![
            "/help",
            "/clear",
            "/new",
            "/reset",
            "/resume",
            "/queue",
            "/rename",
            "/fork",
            "/login",
            "/logout",
            "/setup",
            "/stats",
            "/usage",
            "/status",
            "/image",
            "/images",
            "/model",
            "/effort",
            "/models",
            "/permissions",
            "/allowlist",
            "/undo",
            "/mcp",
            "/skills",
            "/copy",
            "/feedback",
            "/trace",
            "/compact",
            "/settings",
            "/alias",
            "/credits",
            "/paste",
            "/fast",
            "/appearance",
            "/sandbox",
            "/statusline",
            "/sound",
            "/shell",
            "/workspace",
            "/version",
            "/quit",
        ]
    );
}

#[test]
fn a_command_answers_to_its_alias_as_readily_as_to_its_own_name() {
    assert_eq!(
        SLASH_REGISTRY.lookup("/img").map(|spec| spec.kind),
        Some(SlashKind::Image)
    );
    assert_eq!(
        SLASH_REGISTRY.lookup("/usage").map(|spec| spec.kind),
        Some(SlashKind::Usage)
    );

    let quit = SLASH_REGISTRY
        .match_exact("/exit\t")
        .expect("the shipped table gives /quit an /exit alias");
    assert_eq!(quit.command.kind, SlashKind::Quit);
    assert_eq!(quit.token, "/exit");
}

#[test]
fn a_command_that_spends_money_says_so_and_one_that_only_looks_does_not() {
    for command in ["/model", "/credits"] {
        let spec = SLASH_REGISTRY.lookup(command).expect("the shipped table lists it");
        assert!(spec.requires_prompt_credential, "{command}");
    }
    let models = SLASH_REGISTRY
        .lookup("/models")
        .expect("the shipped table lists /models");
    assert!(!models.requires_prompt_credential);
}

#[test]
fn a_command_reads_the_rest_of_the_line_only_up_to_the_first_line_break() {
    assert_eq!(
        SLASH_REGISTRY.matched_prefix("/model\tmodel-id", SlashKind::Model),
        Some("/model")
    );
    assert_eq!(
        SLASH_REGISTRY.matched_prefix("/model\nmodel-id", SlashKind::Model),
        None
    );
}

#[test]
fn an_alias_completion_never_offers_is_still_a_command_a_person_can_type() {
    for command in ["/appearance", "/input", "/maxxing"] {
        assert!(
            SLASH_REGISTRY.lookup(command).is_some(),
            "{command} should reach the appearance command"
        );
    }
    assert!(SLASH_REGISTRY.match_exact("/maxxing\t").is_some());
    assert!(SLASH_REGISTRY.match_exact("/input lines").is_none());
    assert!(SLASH_REGISTRY.match_exact("/unknown").is_none());

    let appearance = SLASH_REGISTRY
        .spec(SlashKind::Appearance)
        .expect("the shipped table lists /appearance");
    assert_eq!(appearance.matched_completion_command("/inp"), None);
}

#[test]
fn undo_is_answered_when_typed_but_never_offered() {
    assert_eq!(parse(SLASH_REGISTRY, "/undo"), ParsedCommand::Undo);
    let offered: Vec<&str> = (0..)
        .map_while(|n| nth_slash_completion(SLASH_REGISTRY, "/undo", n))
        .collect();
    assert!(!offered.contains(&"/undo"), "completion offered {offered:?}");
    assert!(!render_slash_help(SLASH_REGISTRY).contains("/undo"));
}

#[test]
fn the_clipboard_command_says_what_it_attaches() {
    assert_eq!(nth_slash_completion(SLASH_REGISTRY, "/pas", 0), Some("/paste"));
    assert_eq!(
        nth_slash_completion_description(SLASH_REGISTRY, "/pas", 0),
        Some("attach an image from the clipboard when supported")
    );
}

#[test]
fn no_two_shipped_slash_commands_answer_to_the_same_token() {
    let mut seen: Vec<&str> = Vec::new();
    for spec in &SLASH_SPECS {
        seen.push(spec.command);
        seen.extend_from_slice(spec.aliases);
    }
    let count = seen.len();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), count);
}

#[test]
fn no_two_shipped_commands_answer_to_the_same_word() {
    let mut seen: Vec<&str> = Vec::new();
    for spec in &TOP_LEVEL_SPECS {
        seen.push(spec.token);
        seen.extend_from_slice(spec.aliases);
    }
    let count = seen.len();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), count);
}

#[test]
fn every_shipped_command_is_reached_by_the_word_it_is_written_with() {
    for spec in &TOP_LEVEL_SPECS {
        assert_eq!(
            TOP_LEVEL_REGISTRY.kind_from_token(spec.token),
            Some(spec.kind),
            "{}",
            spec.token
        );
        assert_eq!(TOP_LEVEL_REGISTRY.usage(spec.kind), Some(spec.usage));
    }
    assert_eq!(TOP_LEVEL_REGISTRY.kind_from_token("nonesuch"), None);
}

#[test]
fn every_overview_line_that_names_a_command_names_one_that_ships() {
    for group in TOP_LEVEL_REGISTRY.help_groups {
        for entry in group.entries {
            let Some(kind) = entry.kind() else {
                assert!(matches!(entry.summary, HelpEntrySummary::Line(_)));
                continue;
            };
            assert!(
                TOP_LEVEL_REGISTRY.spec(kind).is_some(),
                "{} names a command that does not ship",
                entry.usage
            );
        }
    }
}

#[test]
fn the_one_command_kept_off_the_overview_is_still_reachable_by_name() {
    let hidden: Vec<TopLevelKind> = TOP_LEVEL_SPECS
        .iter()
        .filter(|spec| spec.hidden_from_top_level_help)
        .map(|spec| spec.kind)
        .collect();
    assert_eq!(hidden, vec![TopLevelKind::Resume]);
    assert_eq!(
        TOP_LEVEL_REGISTRY.kind_from_token("--continue"),
        Some(TopLevelKind::Resume)
    );
}

#[test]
fn every_command_that_speaks_json_documents_the_flag_the_same_way() {
    for spec in &TOP_LEVEL_SPECS {
        for option in spec.options {
            if option.flag == "--json" {
                assert_eq!(*option, super::JSON_OPTION, "{}", spec.token);
            }
        }
    }
}
