//! Unit tests for the `surface::parse` module.

use trogonai_harness_config::context_limits::{Limit, Name as ContextLimitName};
use trogonai_harness_types::Channel;

use super::*;
use trogonai_harness_types::service_tier::ServiceTierPreference;

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn catalog() -> TopLevelRegistry {
    trogonai_harness_commands::TOP_LEVEL_REGISTRY
}

#[test]
fn parse_recognizes_every_top_level_command_and_preserves_unknown_commands() {
    let command_catalog = catalog();
    assert_eq!(parse(command_catalog, &args(&[])), Command::Interactive);
    assert_eq!(parse(command_catalog, &args(&["help"])), Command::Help);

    match parse(command_catalog, &args(&["ask", "hello"])) {
        Command::Ask(rest) => assert_eq!(rest.len(), 1),
        other => panic!("expected Command::Ask, got {other:?}"),
    }
    match parse(command_catalog, &args(&["acp", "--model", "m"])) {
        Command::Acp(rest) => assert_eq!(rest.len(), 2),
        other => panic!("expected Command::Acp, got {other:?}"),
    }
    match parse(command_catalog, &args(&["pr", "ready"])) {
        Command::Pr(rest) => assert_eq!(rest.len(), 1),
        other => panic!("expected Command::Pr, got {other:?}"),
    }
    match parse(command_catalog, &args(&["issue", "flaky"])) {
        Command::Issue(rest) => assert_eq!(rest.len(), 1),
        other => panic!("expected Command::Issue, got {other:?}"),
    }
    match parse(command_catalog, &args(&["setup"])) {
        Command::Setup(rest) => assert_eq!(rest.len(), 0),
        other => panic!("expected Command::Setup, got {other:?}"),
    }
    match parse(command_catalog, &args(&["status", "--json"])) {
        Command::Status(rest) => assert_eq!(rest.len(), 1),
        other => panic!("expected Command::Status, got {other:?}"),
    }
    match parse(command_catalog, &args(&["lint", "AGENTS.md", "--json"])) {
        Command::Lint(rest) => assert_eq!(rest, ["AGENTS.md", "--json"]),
        other => panic!("expected Command::Lint, got {other:?}"),
    }
    match parse(command_catalog, &args(&["permissions"])) {
        Command::Permissions(rest) => assert_eq!(rest.len(), 0),
        other => panic!("expected Command::Permissions, got {other:?}"),
    }
    match parse(command_catalog, &args(&["models", "--json"])) {
        Command::Models(rest) => assert_eq!(rest.len(), 1),
        other => panic!("expected Command::Models, got {other:?}"),
    }
    match parse(command_catalog, &args(&["doctor"])) {
        Command::Doctor(rest) => assert_eq!(rest.len(), 0),
        other => panic!("expected Command::Doctor, got {other:?}"),
    }
    match parse(command_catalog, &args(&["provider", "codex"])) {
        Command::Provider(rest) => assert_eq!(rest, vec!["codex".to_owned()]),
        other => panic!("expected Command::Provider, got {other:?}"),
    }
    match parse(command_catalog, &args(&["background"])) {
        Command::Unknown(command) => assert_eq!(command, "background"),
        other => panic!("expected Command::Unknown, got {other:?}"),
    }
    match parse(command_catalog, &args(&["session", "last"])) {
        Command::Session(rest) => assert_eq!(rest.len(), 1),
        other => panic!("expected Command::Session, got {other:?}"),
    }
    match parse(command_catalog, &args(&["sessions", "--json"])) {
        Command::Sessions(rest) => assert_eq!(rest.len(), 1),
        other => panic!("expected Command::Sessions, got {other:?}"),
    }
    match parse(command_catalog, &args(&["resume", "last"])) {
        Command::ResumeSession(invocation) => assert_eq!(invocation.args.len(), 1),
        other => panic!("expected Command::ResumeSession, got {other:?}"),
    }
    match parse(command_catalog, &args(&["credits", "--json"])) {
        Command::Credits(rest) => assert_eq!(rest.len(), 1),
        other => panic!("expected Command::Credits, got {other:?}"),
    }
    match parse(command_catalog, &args(&["usage", "--period", "today"])) {
        Command::Usage(rest) => assert_eq!(rest.len(), 2),
        other => panic!("expected Command::Usage, got {other:?}"),
    }
    match parse(command_catalog, &args(&["upgrade"])) {
        Command::Upgrade(rest) => assert_eq!(rest.len(), 0),
        other => panic!("expected Command::Upgrade, got {other:?}"),
    }
    match parse(command_catalog, &args(&["replay", "tape"])) {
        Command::Replay(rest) => assert_eq!(rest.len(), 1),
        other => panic!("expected Command::Replay, got {other:?}"),
    }
    match parse(command_catalog, &args(&["wat"])) {
        Command::Unknown(value) => assert_eq!(value, "wat"),
        other => panic!("expected Command::Unknown, got {other:?}"),
    }
    match parse(command_catalog, &args(&["task"])) {
        Command::Unknown(value) => assert_eq!(value, "task"),
        other => panic!("expected Command::Unknown, got {other:?}"),
    }
    match parse(command_catalog, &args(&["tasks"])) {
        Command::Unknown(value) => assert_eq!(value, "tasks"),
        other => panic!("expected Command::Unknown, got {other:?}"),
    }
}

#[test]
fn help_aliases_route_to_help() {
    let command_catalog = catalog();
    assert_eq!(parse(command_catalog, &args(&["--help"])), Command::Help);
    assert_eq!(parse(command_catalog, &args(&["-h"])), Command::Help);
}

#[test]
fn usage_arguments_accept_today_7d_or_month() {
    let defaults = parse_usage_args(&args(&[])).expect("defaults parse");
    assert_eq!(defaults.period, UsagePeriod::Month);
    assert_eq!(defaults.format, OutputFormat::Text);

    let selected = parse_usage_args(&args(&["--json", "--period", "7d"])).expect("selected parses");
    assert_eq!(selected.period, UsagePeriod::Days7);
    assert_eq!(selected.format, OutputFormat::Json);

    let today = parse_usage_args(&args(&["--period", "today"])).expect("today parses");
    assert_eq!(today.period, UsagePeriod::Today);

    for invalid in [
        args(&["--period"]),
        args(&["--period", "session"]),
        args(&["--period", "24h"]),
        args(&["--period", "30d"]),
        args(&["--period", "7d", "--period", "month"]),
        args(&["--json", "--json"]),
        args(&["30d"]),
    ] {
        assert_eq!(parse_usage_args(&invalid), Err(InvalidUsageArgsError));
    }
}

#[test]
fn global_launch_modifiers_preserve_repeatable_context_limits_before_the_command() {
    let parsed = parse_global_launch_args(&args(&[
        "--context-limit",
        "skill_chunk_bytes=4096",
        "--context-limit=mcp_description_bytes=off",
        "ask",
        "hello",
    ]))
    .expect("global launch args parse");

    assert_eq!(parsed.modifiers.context_limit_overrides.len(), 2);
    assert_eq!(
        parsed.modifiers.context_limit_overrides[0].name,
        ContextLimitName::SkillChunkBytes
    );
    assert_eq!(parsed.modifiers.context_limit_overrides[0].limit, Limit::Bytes(4096));
    assert_eq!(
        parsed.modifiers.context_limit_overrides[1].name,
        ContextLimitName::McpDescriptionBytes
    );
    assert_eq!(parsed.modifiers.context_limit_overrides[1].limit, Limit::Off);
    assert_eq!(parsed.remaining, args(&["ask", "hello"]));
}

#[test]
fn global_context_limits_reject_missing_values_and_stop_at_the_command() {
    assert_eq!(
        parse_global_launch_args(&args(&["--context-limit"])),
        Err(GlobalLaunchArgsError::MissingContextLimitValue)
    );

    let parsed = parse_global_launch_args(&args(&["ask", "--context-limit", "skill_chunk_bytes=1"]))
        .expect("global launch args parse");
    assert_eq!(parsed.modifiers.context_limit_overrides.len(), 0);
    assert_eq!(parsed.remaining.len(), 3);
}

#[test]
fn global_launch_modifiers_own_repeatable_additional_directories_and_suppression() {
    let parsed = parse_global_launch_args(&args(&[
        "--add-dir",
        "/tmp/shared one",
        "--context-limit=skill_chunk_bytes=2048",
        "--add-dir=/tmp/shared-two",
        "--no-additional-dirs",
        "ask",
        "inspect",
    ]))
    .expect("global launch args parse");

    assert_eq!(parsed.modifiers.additional_directories.len(), 2);
    assert_eq!(
        parsed.modifiers.additional_directories[0],
        PathBuf::from("/tmp/shared one")
    );
    assert_eq!(
        parsed.modifiers.additional_directories[1],
        PathBuf::from("/tmp/shared-two")
    );
    assert!(parsed.modifiers.saved_directories_suppressed);
    assert_eq!(parsed.remaining[0], "ask");
}

#[test]
fn additional_directory_flags_fail_closed_when_malformed() {
    assert_eq!(
        parse_global_launch_args(&args(&["--add-dir"])),
        Err(GlobalLaunchArgsError::MissingAddDirectoryValue)
    );
    assert_eq!(
        parse_global_launch_args(&args(&["--add-dir="])),
        Err(GlobalLaunchArgsError::MissingAddDirectoryValue)
    );
    assert_eq!(
        parse_global_launch_args(&args(&["--no-additional-dirs", "--no-additional-dirs"])),
        Err(GlobalLaunchArgsError::DuplicateAdditionalDirectorySuppression)
    );
}

#[test]
fn global_launch_modifiers_own_provider_model_effort_and_fast_overrides_before_the_command() {
    let parsed = parse_global_launch_args(&args(&[
        "--provider",
        "grok",
        "--model",
        "provider/launch-model",
        "--effort=high",
        "--fast",
        "--add-dir",
        "/tmp/shared",
    ]))
    .expect("global launch args parse");

    assert_eq!(parsed.modifiers.provider_override, Some(ProviderId::Grok));
    assert_eq!(
        parsed.modifiers.model_override.as_deref(),
        Some("provider/launch-model")
    );
    assert_eq!(
        parsed.modifiers.effort_override,
        Some("high".parse().expect("high parses"))
    );
    assert_eq!(parsed.modifiers.fast_override, Some(true));
    assert!(parsed.modifiers.has_model_overrides());
    assert_eq!(parsed.modifiers.additional_directories.len(), 1);
    assert!(parsed.remaining.is_empty());

    let spaced = parse_global_launch_args(&args(&["--model= provider/spaced ", "--effort", "low", "--no-fast"]))
        .expect("spaced global launch args parse");
    assert_eq!(spaced.modifiers.model_override.as_deref(), Some("provider/spaced"));
    assert_eq!(
        spaced.modifiers.effort_override,
        Some("low".parse().expect("low parses"))
    );
    assert_eq!(spaced.modifiers.fast_override, Some(false));

    let untouched = parse_global_launch_args(&args(&["ask", "--fast"])).expect("untouched launch args");
    assert!(!untouched.modifiers.has_model_overrides());
    assert_eq!(untouched.remaining.len(), 2);
}

#[test]
fn global_launch_modifiers_accept_configured_provider_names() {
    let parsed = parse_global_launch_args(&args(&["--provider", "my-llm"])).expect("configured provider launch args");
    let provider = parsed.modifiers.provider_override.expect("provider override");
    assert!(matches!(provider, ProviderId::Configured(_)));
    assert_eq!(provider.label(), "my-llm");
}

#[test]
fn global_model_overrides_fail_closed_when_malformed() {
    assert_eq!(
        parse_global_launch_args(&args(&["--provider"])),
        Err(GlobalLaunchArgsError::MissingProviderValue)
    );
    assert_eq!(
        parse_global_launch_args(&args(&["--provider", "bogus name"])),
        Err(GlobalLaunchArgsError::InvalidProviderValue)
    );
    assert_eq!(
        parse_global_launch_args(&args(&["--model"])),
        Err(GlobalLaunchArgsError::MissingModelValue)
    );
    assert_eq!(
        parse_global_launch_args(&args(&["--model="])),
        Err(GlobalLaunchArgsError::MissingModelValue)
    );
    assert_eq!(
        parse_global_launch_args(&args(&["--effort"])),
        Err(GlobalLaunchArgsError::MissingEffortValue)
    );
    assert_eq!(
        parse_global_launch_args(&args(&["--effort=not an effort"])),
        Err(GlobalLaunchArgsError::InvalidEffortValue)
    );
    assert_eq!(
        parse_global_launch_args(&args(&["--fast", "--no-fast"])),
        Err(GlobalLaunchArgsError::ConflictingFastFlags)
    );
    assert_eq!(
        parse_global_launch_args(&args(&["--no-fast", "--fast"])),
        Err(GlobalLaunchArgsError::ConflictingFastFlags)
    );
}

#[test]
fn parse_acp_args_extracts_known_flags_and_rejects_invalid_arguments() {
    let opts = parse_acp_args(&args(&["--model", "openai/gpt-4o", "--log-file", "/tmp/trogonai.log"]))
        .expect("acp args parse");
    assert_eq!(opts.model.as_deref(), Some("openai/gpt-4o"));
    assert_eq!(opts.log_file.as_deref(), Some("/tmp/trogonai.log"));

    assert_eq!(parse_acp_args(&args(&["--unknown"])), Err(InvalidAcpArgsError));
    assert_eq!(parse_acp_args(&args(&["--model"])), Err(InvalidAcpArgsError));
    assert_eq!(parse_acp_args(&args(&["--log-file"])), Err(InvalidAcpArgsError));
    assert_eq!(
        parse_acp_args(&args(&["--model", "first", "--model", "second"])),
        Err(InvalidAcpArgsError)
    );
}

#[test]
fn parse_local_surface_args_accepts_only_json() {
    let empty = parse_local_surface_args(&args(&[])).expect("empty parses");
    assert_eq!(empty.format, OutputFormat::Text);

    let opts = parse_local_surface_args(&args(&["--json"])).expect("json parses");
    assert_eq!(opts.format, OutputFormat::Json);

    assert_eq!(
        parse_local_surface_args(&args(&["--wat"])),
        Err(InvalidLocalSurfaceArgsError)
    );
}

#[test]
fn parse_upgrade_args_accepts_a_remembered_release_channel() {
    let defaults = parse_upgrade_args(&args(&[])).expect("defaults parse");
    assert_eq!(defaults.format, OutputFormat::Text);
    assert_eq!(defaults.channel, None);

    let selected = parse_upgrade_args(&args(&["--channel", "dev", "--json"])).expect("selected parses");
    assert_eq!(selected.format, OutputFormat::Json);
    assert_eq!(selected.channel, Channel::parse("dev"));

    let stable = parse_upgrade_args(&args(&["--channel=stable"])).expect("stable parses");
    assert_eq!(stable.channel, Channel::parse("stable"));

    assert_eq!(
        parse_upgrade_args(&args(&["--channel", "nightly"])),
        Err(InvalidUpgradeArgsError)
    );
    assert_eq!(
        parse_upgrade_args(&args(&["--channel=dev", "--channel=stable"])),
        Err(InvalidUpgradeArgsError)
    );
}

#[test]
fn parse_session_list_args_supports_bounded_canonical_pagination() {
    let empty = parse_session_list_args(&args(&[])).expect("empty parses");
    assert_eq!(empty.format, OutputFormat::Text);
    assert_eq!(empty.limit, trogonai_harness_session::SESSION_LIST_MAX_LIMIT);
    assert_eq!(empty.continuation, None);

    let paged = parse_session_list_args(&args(&[
        "--json",
        "--all",
        "--limit",
        "2",
        "--cursor",
        "v1:20:session-a",
    ]))
    .expect("paged parses");
    assert_eq!(paged.format, OutputFormat::Json);
    assert_eq!(paged.scope, SessionListScope::AllWorkspaces);
    assert_eq!(paged.limit, 2);
    let continuation = paged.continuation.expect("a continuation was parsed");
    assert_eq!(continuation.updated_at_ms.as_millis(), 20);
    assert_eq!(continuation.id.as_str(), "session-a");

    assert_eq!(
        parse_session_list_args(&args(&["--all", "--all"])),
        Err(InvalidLocalSurfaceArgsError)
    );
    assert_eq!(
        parse_session_list_args(&args(&["--limit", "0"])),
        Err(InvalidLocalSurfaceArgsError)
    );
    assert_eq!(
        parse_session_list_args(&args(&["--limit", "101"])),
        Err(InvalidLocalSurfaceArgsError)
    );
    assert_eq!(
        parse_session_list_args(&args(&["--limit", "2", "--limit", "3"])),
        Err(InvalidLocalSurfaceArgsError)
    );
    assert_eq!(
        parse_session_list_args(&args(&["--cursor"])),
        Err(InvalidLocalSurfaceArgsError)
    );
    assert_eq!(
        parse_session_list_args(&args(&["--cursor", "v1:020:session-a"])),
        Err(InvalidLocalSurfaceArgsError)
    );
    assert_eq!(
        parse_session_list_args(&args(&["--cursor", "v2:20:session-a"])),
        Err(InvalidLocalSurfaceArgsError)
    );
    assert_eq!(
        parse_session_list_args(&args(&["--cursor", "v1:20:../unsafe"])),
        Err(InvalidLocalSurfaceArgsError)
    );
}

#[test]
fn parse_session_detail_args_owns_string_ids() {
    let latest = parse_session_detail_args(&args(&["last", "--json"])).expect("latest parses");
    assert_eq!(latest.format, OutputFormat::Json);
    assert_eq!(latest.target, Some(SessionDetailTarget::Last));

    let specific = parse_session_detail_args(&args(&[" sess-1 "])).expect("specific parses");
    match specific.target {
        Some(SessionDetailTarget::Id(value)) => assert_eq!(value, "sess-1"),
        other => panic!("expected SessionDetailTarget::Id, got {other:?}"),
    }

    assert_eq!(
        parse_session_detail_args(&args(&["a", "b"])),
        Err(InvalidSessionDetailArgsError)
    );
    assert_eq!(
        parse_session_detail_args(&args(&[""])),
        Err(InvalidSessionDetailArgsError)
    );
}

#[test]
fn parse_session_detail_args_accepts_explicit_id_flag() {
    let specific = parse_session_detail_args(&args(&["--id", "release.2026.06", "--json"])).expect("specific parses");

    assert_eq!(specific.format, OutputFormat::Json);
    match specific.target {
        Some(SessionDetailTarget::Last) => panic!("expected an exact resume id"),
        Some(SessionDetailTarget::Id(id)) => assert_eq!(id, "release.2026.06"),
        None => panic!("expected a target"),
    }
}

#[test]
fn parse_session_detail_args_treats_last_after_id_flag_as_exact_id() {
    let specific = parse_session_detail_args(&args(&["--id", "last"])).expect("specific parses");

    match specific.target {
        Some(SessionDetailTarget::Last) => panic!("expected an exact resume id"),
        Some(SessionDetailTarget::Id(id)) => assert_eq!(id, "last"),
        None => panic!("expected a target"),
    }
}

#[test]
fn parse_session_migration_args_accepts_positional_and_exact_ids() {
    let positional =
        parse_session_migration_args(&args(&["session.v2", "--allow-large", "--json"])).expect("positional parses");
    assert_eq!(positional.session_id, "session.v2");
    assert!(positional.allow_large);
    assert_eq!(positional.format, OutputFormat::Json);

    let exact = parse_session_migration_args(&args(&["--id", "--allow-large", "--json"])).expect("exact parses");
    assert_eq!(exact.session_id, "--allow-large");
    assert!(!exact.allow_large);
    assert_eq!(exact.format, OutputFormat::Json);
}

#[test]
fn parse_session_migration_args_rejects_missing_repeated_and_mixed_targets() {
    assert_eq!(
        parse_session_migration_args(&args(&["--id"])),
        Err(InvalidSessionMigrationArgsError)
    );
    assert_eq!(
        parse_session_migration_args(&args(&["session.v2", "--id", "session.v3"])),
        Err(InvalidSessionMigrationArgsError)
    );
    assert_eq!(
        parse_session_migration_args(&args(&["session.v2", "session.v3"])),
        Err(InvalidSessionMigrationArgsError)
    );
}

#[test]
fn parse_session_recovery_args_accepts_exact_ids_and_rejects_ambiguity() {
    let positional = parse_session_recovery_args(&args(&["session.v3", "--json"])).expect("positional parses");
    assert_eq!(positional.session_id, "session.v3");
    assert_eq!(positional.format, OutputFormat::Json);

    let exact = parse_session_recovery_args(&args(&["--id", "last"])).expect("exact parses");
    assert_eq!(exact.session_id, "last");

    assert_eq!(
        parse_session_recovery_args(&args(&["--id"])),
        Err(InvalidSessionRecoveryArgsError)
    );
    assert_eq!(
        parse_session_recovery_args(&args(&["first", "second"])),
        Err(InvalidSessionRecoveryArgsError)
    );
}

#[test]
fn parse_resume_args_defaults_to_last_owns_ids_and_rejects_invalid_input() {
    let command_catalog = catalog();
    let implicit = parse_resume_args(command_catalog, &args(&[]), false).expect("implicit parses");
    assert_eq!(implicit, ResumeTarget::Last);

    let explicit = parse_resume_args(command_catalog, &args(&["last"]), false).expect("explicit parses");
    assert_eq!(explicit, ResumeTarget::Last);

    let target = parse_resume_args(command_catalog, &args(&[" rust-session-123 "]), false).expect("target parses");
    match target {
        ResumeTarget::Id(value) => assert_eq!(value, "rust-session-123"),
        other => panic!("expected ResumeTarget::Id, got {other:?}"),
    }

    assert_eq!(
        parse_resume_args(command_catalog, &args(&["a", "b"]), false),
        Err(ResumeArgsError)
    );
    assert_eq!(
        parse_resume_args(command_catalog, &args(&["   "]), false),
        Err(ResumeArgsError)
    );
}

#[test]
fn parse_resume_args_accepts_explicit_id_flag() {
    let command_catalog = catalog();
    let target = parse_resume_args(command_catalog, &args(&["--id", "release.2026.06"]), false).expect("target parses");

    match target {
        ResumeTarget::Pick | ResumeTarget::Last => panic!("expected an exact resume id"),
        ResumeTarget::Id(id) => assert_eq!(id, "release.2026.06"),
    }
}

#[test]
fn parse_resume_args_accepts_an_operand_on_the_top_level_resume_flag() {
    let command_catalog = catalog();
    let target =
        parse_resume_args(command_catalog, &args(&["--resume", "rust-session-123"]), true).expect("target parses");

    match target {
        ResumeTarget::Pick | ResumeTarget::Last => panic!("expected an exact resume id"),
        ResumeTarget::Id(id) => assert_eq!(id, "rust-session-123"),
    }

    let latest = parse_resume_args(command_catalog, &args(&["--resume", "last"]), true).expect("latest parses");
    assert_eq!(latest, ResumeTarget::Last);
}

#[test]
fn parse_resume_args_treats_last_after_id_flag_as_exact_id() {
    let command_catalog = catalog();
    let target = parse_resume_args(command_catalog, &args(&["--id", "last"]), false).expect("target parses");

    match target {
        ResumeTarget::Pick | ResumeTarget::Last => panic!("expected an exact resume id"),
        ResumeTarget::Id(id) => assert_eq!(id, "last"),
    }
}

#[test]
fn parse_interactive_launch_shares_native_resume_grammar() {
    let command_catalog = catalog();
    let cases: [(Vec<String>, Option<&str>); 3] = [
        (args(&["--resume"]), None),
        (args(&["--resume", "last"]), None),
        (args(&["--resume", "rust-session-123"]), Some("rust-session-123")),
    ];
    for (case_args, expected_id) in cases {
        let parsed = parse_interactive_launch(&case_args, command_catalog).expect("interactive launch parses");
        match parsed {
            InteractiveLaunchParseResult::Interactive(launch) => {
                let target = launch.requested_resume.expect("a resume target was requested");
                if let Some(expected_id) = expected_id {
                    match target {
                        ResumeTarget::Id(id) => assert_eq!(id, expected_id),
                        ResumeTarget::Pick | ResumeTarget::Last => {
                            panic!("expected an exact resume id")
                        }
                    }
                } else {
                    assert_eq!(target, ResumeTarget::Last);
                }
            }
            InteractiveLaunchParseResult::NonInteractive(_) => {
                panic!("expected an interactive launch")
            }
        }
    }

    assert_eq!(
        parse_interactive_launch(&args(&["--resume", "one", "two"]), command_catalog),
        Err(ParseInteractiveLaunchError::Resume(ResumeArgsError))
    );
    assert_eq!(
        parse_interactive_launch(&args(&["--add-dir"]), command_catalog),
        Err(ParseInteractiveLaunchError::GlobalLaunchArgs(
            GlobalLaunchArgsError::MissingAddDirectoryValue
        ))
    );
}

#[test]
fn parse_workflow_args_consumes_leading_flags_and_joins_remaining_context_exactly() {
    let opts = parse_workflow_args(&args(&["--auto", "--create", "ready", "for", "review"]));
    assert!(opts.auto_permission);
    assert!(opts.create);
    assert_eq!(opts.context, "ready for review");

    let later_flag = parse_workflow_args(&args(&["context", "--auto"]));
    assert!(!later_flag.auto_permission);
    assert!(!later_flag.create);
    assert_eq!(later_flag.context, "context --auto");

    let empty = parse_workflow_args(&args(&[]));
    assert_eq!(empty.context, "");
}
#[test]
fn premium_latency_launch_flags_preserve_an_explicit_off() {
    for (flag, expected) in [
        ("--ultrafast", ServiceTierPreference::Ultrafast),
        ("--no-ultrafast", ServiceTierPreference::Off),
    ] {
        let parsed = parse_global_launch_args(&args(&[flag, "resume", "s1"])).unwrap();
        assert_eq!(parsed.modifiers.service_tier_override, Some(expected));
    }
    assert!(matches!(
        parse_global_launch_args(&args(&["--ultrafast", "--no-ultrafast"])),
        Err(GlobalLaunchArgsError::ConflictingUltrafastFlags)
    ));
}
#[test]
fn premium_latency_acp_flags_and_fast_conflicts_match_upstream() {
    assert_eq!(
        parse_acp_args(&args(&["--no-ultrafast"]))
            .unwrap()
            .service_tier_override,
        Some(ServiceTierPreference::Off)
    );
    assert_eq!(
        parse_acp_args(&args(&["--ultrafast"])).unwrap().service_tier_override,
        Some(ServiceTierPreference::Ultrafast)
    );
    assert!(parse_acp_args(&args(&["--ultrafast", "--no-ultrafast"])).is_err());
    for flags in [["--fast", "--ultrafast"], ["--ultrafast", "--fast"]] {
        assert!(parse_global_launch_args(&args(&flags)).is_err());
    }
    assert_eq!(
        parse_global_launch_args(&args(&["--fast"]))
            .unwrap()
            .modifiers
            .service_tier_override,
        Some(ServiceTierPreference::Off)
    );
}
