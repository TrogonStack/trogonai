//! Unit tests for the `ask::run::options` module.

use super::*;
use trogonai_harness_types::service_tier::ServiceTierPreference;

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

#[test]
fn the_ask_model_flag_routes_the_run_before_the_prompt_is_read() {
    let model = trogonai_harness_types::ModelId::new("gpt-run").expect("a model id");
    assert_eq!(
        run_route(&args(&["--model", " gpt-run ", "--json"])),
        RunRoute::saved().with_model(model)
    );
    assert_eq!(run_route(&args(&["hello"])), RunRoute::saved());
    assert_eq!(run_route(&args(&["--model"])), RunRoute::saved());
}

#[test]
fn joins_positional_words_with_spaces() {
    let opts = parse_options_with_stdin(&args(&["hello", "world"]), StdinSource::Tty).unwrap();
    assert_eq!(opts.prompt, "hello world");
}

#[test]
fn rejects_repeated_permission_override() {
    let err = parse_options_with_stdin(&args(&["--auto", "--yolo", "hi"]), StdinSource::Tty)
        .unwrap_err()
        .error;
    assert!(matches!(err, AskOptionsError::InvalidAskArgs(_)), "{err:?}");
}

fn rule(permission: &str, pattern: &str, action: &str) -> trogonai_harness_permissions::PermissionRule {
    trogonai_harness_permissions::PermissionRule::new(
        permission,
        pattern,
        trogonai_harness_contracts::PermissionAction::parse(action).unwrap(),
    )
}

fn scratch_file(name: &str, contents: &[u8]) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("trogonai-ask-options-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, contents).unwrap();
    path
}

#[test]
fn timeout_and_max_duration_take_whole_positive_seconds() {
    let parsed = parse_options_with_stdin(
        &args(&["--timeout", "30", "--max-duration=600", "hi"]),
        StdinSource::Tty,
    )
    .unwrap();
    assert_eq!(parsed.timeout_ms, Some(30_000));
    assert_eq!(parsed.max_duration, Some(std::time::Duration::from_secs(600)));
    let unset = parse_options_with_stdin(&args(&["hi"]), StdinSource::Tty).unwrap();
    assert_eq!((unset.timeout_ms, unset.max_duration), (None, None));
    for argv in [
        &["--timeout", "0", "hi"][..],
        &["--timeout", "soon", "hi"],
        &["--timeout=-1", "hi"],
        &["--max-duration", "0", "hi"],
        &["--max-duration", "1.5", "hi"],
        &["--max-duration"],
    ] {
        assert!(
            matches!(
                parse_options_with_stdin(&args(argv), StdinSource::Tty)
                    .unwrap_err()
                    .error,
                AskOptionsError::InvalidAskArgs(_)
            ),
            "{argv:?}"
        );
    }
}

#[test]
fn allow_and_deny_flags_become_rules_in_the_order_given() {
    let parsed = parse_options_with_stdin(
        &args(&[
            "--allow",
            "write_file",
            "--deny=bash:git push*",
            "--allow= edit : src/** ",
            "hi",
        ]),
        StdinSource::Tty,
    )
    .unwrap();
    assert_eq!(
        parsed.permission_rules,
        vec![
            rule("write_file", "*", "allow"),
            rule("bash", "git push*", "deny"),
            rule("edit", "src/**", "allow"),
        ]
    );
}

#[test]
fn a_rule_with_no_permission_or_an_empty_pattern_is_refused() {
    for argv in [
        &["--allow", "", "hi"][..],
        &["--deny", ":src/**", "hi"],
        &["--allow", "edit:", "hi"],
        &["--allow"],
        &["--permissions-file=", "hi"],
    ] {
        assert!(
            matches!(
                parse_options_with_stdin(&args(argv), StdinSource::Tty)
                    .unwrap_err()
                    .error,
                AskOptionsError::InvalidAskArgs(_)
            ),
            "{argv:?}"
        );
    }
}

#[test]
fn a_contract_flag_names_the_file_the_run_is_held_to() {
    let parsed = parse_options_with_stdin(&args(&["--contract", "c.json", "hi"]), StdinSource::Tty).unwrap();
    assert_eq!(parsed.contract_path, Some(std::path::PathBuf::from("c.json")));
    let joined = parse_options_with_stdin(&args(&["--contract=c.json", "hi"]), StdinSource::Tty).unwrap();
    assert_eq!(joined.contract_path, Some(std::path::PathBuf::from("c.json")));
}

#[test]
fn a_run_cannot_be_held_to_two_contracts() {
    assert!(matches!(
        parse_options_with_stdin(
            &args(&["--contract", "a.json", "--contract", "b.json", "hi"]),
            StdinSource::Tty
        )
        .unwrap_err()
        .error,
        AskOptionsError::InvalidAskArgs(_)
    ));
}

#[test]
fn a_permissions_file_is_read_through_the_settings_parser_in_place() {
    let path = scratch_file("rules.json", br#"{"read":"allow","edit":{"docs/**":"deny"}}"#);
    let parsed = parse_options_with_stdin(
        &args(&[
            "--deny",
            "read",
            "--permissions-file",
            path.to_str().unwrap(),
            "--deny",
            "edit",
            "hi",
        ]),
        StdinSource::Tty,
    )
    .unwrap();
    assert_eq!(
        parsed.permission_rules,
        vec![
            rule("read", "*", "deny"),
            rule("read", "*", "allow"),
            rule("edit", "docs/**", "deny"),
            rule("edit", "*", "deny"),
        ]
    );
}

#[test]
fn a_permissions_file_that_is_missing_oversized_or_not_rules_is_refused() {
    let missing = std::env::temp_dir().join("trogonai-ask-options-does-not-exist.json");
    let oversized = scratch_file("oversized.json", &vec![b' '; PERMISSIONS_FILE_BYTE_LIMIT as usize + 1]);
    for (path, expected) in [
        (missing, AskOptionsError::PermissionsFileReadFailed),
        (oversized, AskOptionsError::PermissionsFileReadFailed),
        (
            scratch_file("not-json.json", b"allow everything"),
            AskOptionsError::InvalidPermissionsFile,
        ),
        (
            scratch_file("unknown-action.json", br#"{"edit":"permit"}"#),
            AskOptionsError::InvalidPermissionsFile,
        ),
        (
            scratch_file("wrong-shape.json", br#"["allow"]"#),
            AskOptionsError::InvalidPermissionsFile,
        ),
    ] {
        assert_eq!(
            parse_options_with_stdin(
                &args(&["--permissions-file", path.to_str().unwrap(), "hi"]),
                StdinSource::Tty,
            )
            .unwrap_err()
            .error,
            expected,
            "{path:?}"
        );
    }
}

#[test]
fn the_early_route_parse_never_reads_a_permissions_file() {
    let route = run_route(&args(&[
        "--permissions-file",
        "/nonexistent/trogonai-rules.json",
        "--model",
        "m",
        "hi",
    ]));
    assert_eq!(
        route,
        RunRoute::saved().with_model(trogonai_harness_types::ModelId::new("m").unwrap())
    );
}

#[test]
fn output_format_selects_text_json_or_stream_json() {
    let text = parse_options_with_stdin(&args(&["--output-format", "text", "hi"]), StdinSource::Tty).unwrap();
    assert!(!text.json_output && !text.stream_events);
    let json = parse_options_with_stdin(&args(&["--output-format=json", "hi"]), StdinSource::Tty).unwrap();
    assert!(json.json_output && !json.stream_events);
    let stream = parse_options_with_stdin(&args(&["--output-format", "stream-json", "hi"]), StdinSource::Tty).unwrap();
    assert!(stream.json_output && stream.stream_events);
    let alias =
        parse_options_with_stdin(&args(&["--json", "--output-format", "json", "hi"]), StdinSource::Tty).unwrap();
    assert!(alias.json_output && !alias.stream_events);
}

#[test]
fn conflicting_or_unknown_output_formats_are_refused() {
    for argv in [
        &["--json", "--output-format", "stream-json", "hi"][..],
        &["--output-format", "stream-json", "--json", "hi"],
        &["--output-format", "text", "--json", "hi"],
        &["--output-format", "json", "--output-format", "text", "hi"],
        &["--output-format", "yaml", "hi"],
        &["--output-format"],
    ] {
        assert!(
            matches!(
                parse_options_with_stdin(&args(argv), StdinSource::Tty)
                    .unwrap_err()
                    .error,
                AskOptionsError::InvalidAskArgs(_)
            ),
            "{argv:?}"
        );
    }
}

/// The JSON format a refused command line is reported in.
fn refused_format(words: &[&str]) -> Option<OutputFormat> {
    parse_options_with_stdin(&args(words), StdinSource::Tty)
        .unwrap_err()
        .json_format
}

#[test]
fn a_refused_flag_is_reported_in_the_format_every_spelling_asks_for() {
    for (words, format) in [
        (&["--json", "--bogus"][..], Some(OutputFormat::Json)),
        (&["--bogus", "--json"][..], Some(OutputFormat::Json)),
        (
            &["--bogus", "--output-format", "stream-json"][..],
            Some(OutputFormat::StreamJson),
        ),
        (&["--bogus", "--output-format=json"][..], Some(OutputFormat::Json)),
        (&["--output-format", "text", "--json"][..], Some(OutputFormat::Json)),
        (&["--json", "--output-format", "text"][..], None),
        (&["--bogus", "--", "--json"][..], None),
        (&["--bogus"][..], None),
    ] {
        assert_eq!(refused_format(words), format, "{words:?}");
    }
}

#[test]
fn a_refused_flag_is_reported_as_json_when_a_flag_value_is_dashdash() {
    for words in [
        &["--system", "--", "--json", "--bogus"][..],
        &["--system", "--", "--bogus", "--json"][..],
        &["--bogus", "--system", "--", "--json"][..],
        &["--system", "--", "--json", "--timeout"][..],
    ] {
        assert_eq!(refused_format(words), Some(OutputFormat::Json), "{words:?}");
    }
}

#[test]
fn a_repeated_resume_takes_its_value_before_it_is_refused() {
    for flag in ["--resume", "--resume-id"] {
        let after_dashdash = ["--resume", "last", flag, "--", "--json"];
        assert_eq!(refused_format(&after_dashdash), Some(OutputFormat::Json), "{flag}");
        assert_eq!(refused_format(&["--resume", "last", flag, "--json"]), None, "{flag}");
    }
}

#[test]
fn a_refusal_after_the_flags_keeps_the_format_they_chose_when_a_flag_value_is_dashdash() {
    for (words, format) in [
        (&["--system", "--", "--json"][..], Some(OutputFormat::Json)),
        (
            &["--system", "--", "--output-format", "stream-json"][..],
            Some(OutputFormat::StreamJson),
        ),
        (
            &["--system", "--", "--json", "--no-save", "--resume", "last", "x"][..],
            Some(OutputFormat::Json),
        ),
        (&["--system", "--"][..], None),
    ] {
        let refused = parse_options_with_stdin(&args(words), StdinSource::Tty).unwrap_err();

        assert_eq!(refused.json_format, format, "{words:?}");
    }
}

#[test]
fn resume_last_is_distinguished_from_resume_id_last() {
    let by_alias = parse_options_with_stdin(&args(&["--resume", "last", "hi"]), StdinSource::Tty).unwrap();
    assert_eq!(by_alias.resume_target, Some(ResumeTarget::Last));

    let by_exact_id = parse_options_with_stdin(&args(&["--resume-id", "last", "hi"]), StdinSource::Tty).unwrap();
    assert_eq!(
        by_exact_id.resume_target,
        Some(ResumeTarget::Id(SessionId::new("last").unwrap()))
    );
}

#[test]
fn no_save_and_resume_conflict() {
    let err = parse_options_with_stdin(&args(&["--no-save", "--resume", "abc", "hi"]), StdinSource::Tty)
        .unwrap_err()
        .error;
    assert_eq!(err, AskOptionsError::NoSaveResumeConflict);
}

#[test]
fn continue_recovery_needs_a_resume_target_and_nothing_else() {
    let err = parse_options_with_stdin(&args(&["--continue-recovery"]), StdinSource::Tty)
        .unwrap_err()
        .error;
    assert!(matches!(err, AskOptionsError::InvalidAskArgs(_)), "{err:?}");

    let ok = parse_options_with_stdin(&args(&["--continue-recovery", "--resume", "abc"]), StdinSource::Tty).unwrap();
    assert_eq!(ok.prompt, "");
}

#[test]
fn missing_prompt_falls_back_to_stdin_and_a_tty_source_is_rejected() {
    let err = parse_options_with_stdin(&args(&[]), StdinSource::Tty)
        .unwrap_err()
        .error;
    assert_eq!(err, AskOptionsError::MissingPrompt);
}

#[test]
fn an_empty_prompt_argument_is_rejected_as_missing() {
    let err = parse_options_with_stdin(&args(&[""]), StdinSource::Tty)
        .unwrap_err()
        .error;
    assert_eq!(err, AskOptionsError::MissingPrompt);
}

#[test]
fn a_prompt_of_only_spaces_is_rejected_as_missing() {
    let err = parse_options_with_stdin(&args(&["   "]), StdinSource::Tty)
        .unwrap_err()
        .error;
    assert_eq!(err, AskOptionsError::MissingPrompt);
}

#[test]
fn prompt_arguments_of_only_tabs_and_newlines_are_rejected_as_missing() {
    let err = parse_options_with_stdin(&args(&["\t", "\n", " \r\n "]), StdinSource::Tty)
        .unwrap_err()
        .error;
    assert_eq!(err, AskOptionsError::MissingPrompt);
}

#[test]
fn a_blank_prompt_argument_is_not_rescued_by_stdin() {
    let err = parse_options_with_stdin(&args(&["  "]), StdinSource::Bytes(b"hello".to_vec()))
        .unwrap_err()
        .error;
    assert_eq!(err, AskOptionsError::MissingPrompt);
}

#[test]
fn a_blank_prompt_with_an_image_is_rejected_as_missing() {
    let err = parse_options_with_stdin(&args(&["--image", "shot.png", " "]), StdinSource::Tty)
        .unwrap_err()
        .error;
    assert_eq!(err, AskOptionsError::MissingPrompt);
}

#[test]
fn a_prompt_argument_keeps_its_surrounding_spaces() {
    let opts = parse_options_with_stdin(&args(&["  fix the bug "]), StdinSource::Tty).unwrap();
    assert_eq!(opts.prompt, "  fix the bug ");
}

#[test]
fn stdin_bytes_source_is_trimmed() {
    let opts = parse_options_with_stdin(&args(&[]), StdinSource::Bytes(b"  hello there  \n".to_vec())).unwrap();
    assert_eq!(opts.prompt, "hello there");
}

#[test]
fn stdin_bytes_over_the_limit_are_rejected() {
    let big = vec![b'a'; STDIN_PROMPT_RESOURCE_BYTE_LIMIT + 1];
    let err = parse_options_with_stdin(&args(&[]), StdinSource::Bytes(big))
        .unwrap_err()
        .error;
    assert_eq!(err, AskOptionsError::PromptResourceLimitExceeded);
}

#[test]
fn rejects_text_that_is_not_model_safe() {
    let err = parse_options_with_stdin(&args(&[]), StdinSource::Bytes(b"nul\0byte".to_vec()))
        .unwrap_err()
        .error;
    assert_eq!(err, AskOptionsError::InvalidPromptText);
}

#[test]
fn parses_timeout_seconds_into_milliseconds() {
    assert_eq!(parse_timeout_ms("5"), Some(5000));
    assert_eq!(parse_timeout_ms("not-a-number"), None);
    assert_eq!(parse_timeout_ms("-1"), None);
}

#[test]
fn reader_over_the_limit_is_rejected_without_buffering_it_all() {
    let big = [b'a'; 32];
    let err = read_prompt_from_reader(&mut &big[..], 8).unwrap_err();
    assert_eq!(err, AskOptionsError::PromptResourceLimitExceeded);
}

#[test]
fn reader_at_the_limit_is_accepted() {
    let exact = [b'a'; 8];
    let text = read_prompt_from_reader(&mut &exact[..], 8).unwrap();
    assert_eq!(text.len(), 8);
}

#[test]
fn parse_options_accepts_provider_routing_flags_and_rejects_malformed_values() {
    let options = parse_options_with_stdin(
        &args(&["--provider-order", "azure,anthropic", "--provider-strict", "hello"]),
        StdinSource::Tty,
    )
    .unwrap();
    assert_eq!(
        options.provider_routing.order(),
        Some(&ProviderOrder::from_slugs(["azure", "anthropic"]).unwrap())
    );
    assert_eq!(options.provider_routing.strict(), Some(true));
    assert_eq!(options.prompt, "hello");

    let equals_form = parse_options_with_stdin(
        &args(&["--provider-order=bedrock", "--no-provider-strict", "hello"]),
        StdinSource::Tty,
    )
    .unwrap();
    assert_eq!(
        equals_form.provider_routing.order(),
        Some(&ProviderOrder::from_slugs(["bedrock"]).unwrap())
    );
    assert_eq!(equals_form.provider_routing.strict(), Some(false));

    let defaulted = parse_options_with_stdin(&args(&["hello"]), StdinSource::Tty).unwrap();
    assert!(defaulted.provider_routing.is_empty());

    for refused in [
        &["--provider-order"][..],
        &["--provider-order=Bad Slug", "hello"][..],
        &["--provider-order", " , ", "hello"][..],
        &["--provider-strict", "--no-provider-strict", "hello"][..],
    ] {
        assert!(
            matches!(
                parse_options_with_stdin(&args(refused), StdinSource::Tty)
                    .unwrap_err()
                    .error,
                AskOptionsError::InvalidAskArgs(_)
            ),
            "{refused:?}"
        );
    }
}

#[test]
fn parse_options_preserves_model_effort_and_fast_overrides() {
    let options = parse_options_with_stdin(
        &args(&[
            "--model",
            "provider/override-model",
            "--effort",
            "high",
            "--fast",
            "hello",
        ]),
        StdinSource::Tty,
    )
    .unwrap();
    assert_eq!(options.model_override.as_deref(), Some("provider/override-model"));
    assert_eq!(options.effort_override, Some("high".parse().expect("high parses")));
    assert_eq!(options.fast_override, Some(true));
    assert_eq!(options.prompt, "hello");

    let off = parse_options_with_stdin(&args(&["--no-fast", "hello"]), StdinSource::Tty).unwrap();
    assert_eq!(off.fast_override, Some(false));

    let defaulted = parse_options_with_stdin(&args(&["hello"]), StdinSource::Tty).unwrap();
    assert!(defaulted.model_override.is_none());
    assert!(defaulted.effort_override.is_none());
    assert!(defaulted.fast_override.is_none());

    let last_model = parse_options_with_stdin(
        &args(&["--model", "first/model", "--model", "second/model", "hello"]),
        StdinSource::Tty,
    )
    .unwrap();
    assert_eq!(last_model.model_override.as_deref(), Some("second/model"));
}

#[test]
fn parse_options_rejects_invalid_model_effort_and_fast_flag_forms() {
    assert!(matches!(
        parse_options_with_stdin(&args(&["--model"]), StdinSource::Tty)
            .unwrap_err()
            .error,
        AskOptionsError::InvalidAskArgs(_)
    ));
    assert!(matches!(
        parse_options_with_stdin(&args(&["--model", "  ", "hello"]), StdinSource::Tty)
            .unwrap_err()
            .error,
        AskOptionsError::InvalidAskArgs(_)
    ));
    assert!(matches!(
        parse_options_with_stdin(&args(&["--effort"]), StdinSource::Tty)
            .unwrap_err()
            .error,
        AskOptionsError::InvalidAskArgs(_)
    ));
    assert!(matches!(
        parse_options_with_stdin(&args(&["--effort", "not an effort", "hello"]), StdinSource::Tty)
            .unwrap_err()
            .error,
        AskOptionsError::InvalidAskArgs(_)
    ));
    assert!(matches!(
        parse_options_with_stdin(&args(&["--fast", "--no-fast", "hello"]), StdinSource::Tty)
            .unwrap_err()
            .error,
        AskOptionsError::InvalidAskArgs(_)
    ));
    assert!(matches!(
        parse_options_with_stdin(&args(&["--no-fast", "--fast", "hello"]), StdinSource::Tty)
            .unwrap_err()
            .error,
        AskOptionsError::InvalidAskArgs(_)
    ));

    let literal = parse_options_with_stdin(&args(&["--", "--model", "--fast"]), StdinSource::Tty).unwrap();
    assert!(literal.model_override.is_none());
    assert!(literal.fast_override.is_none());
    assert_eq!(literal.prompt, "--model --fast");
}
#[test]
fn premium_latency_ask_flags_are_optional_and_can_explicitly_disable_it() {
    for (flag, expected) in [
        ("--ultrafast", ServiceTierPreference::Ultrafast),
        ("--no-ultrafast", ServiceTierPreference::Off),
    ] {
        let options = parse_options_with_stdin(&args(&[flag, "hello"]), StdinSource::Tty).unwrap();
        assert_eq!(options.service_tier_override, Some(expected));
    }
    assert!(parse_options_with_stdin(&args(&["--ultrafast", "--no-ultrafast", "hello"]), StdinSource::Tty).is_err());
    assert_eq!(
        parse_options_with_stdin(&args(&["hello"]), StdinSource::Tty)
            .unwrap()
            .service_tier_override,
        None
    );
}

/// Every `--flag` the parser source names, so a flag added to the parser is
/// seen here without anyone listing it by hand.
fn flags_named_in_the_parser() -> std::collections::BTreeSet<String> {
    let source = include_str!("../options.rs");
    source
        .match_indices("\"--")
        .map(|(start, _)| {
            source[start + 1..]
                .chars()
                .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
                .collect::<String>()
        })
        .filter(|flag| flag.len() > 2)
        .collect()
}

fn flags_in_the_ask_help() -> std::collections::BTreeSet<String> {
    trogonai_harness_commands::TOP_LEVEL_REGISTRY
        .spec(trogonai_harness_commands::TopLevelKind::Ask)
        .expect("ask has a spec")
        .options
        .iter()
        .filter_map(|option| option.flag.split_whitespace().next())
        .filter(|flag| *flag != "--")
        .map(str::to_owned)
        .collect()
}

/// Flags `ask` accepts and leaves out of its help on purpose. `--verbose` is
/// accepted so a script that passes it is not refused, but it changes nothing.
const FLAGS_KEPT_OUT_OF_THE_ASK_HELP: [&str; 1] = ["--verbose"];

#[test]
fn every_flag_ask_parses_is_in_its_help() {
    let help = flags_in_the_ask_help();
    let missing: Vec<String> = flags_named_in_the_parser()
        .into_iter()
        .filter(|flag| !help.contains(flag) && !FLAGS_KEPT_OUT_OF_THE_ASK_HELP.contains(&flag.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "ask parses these flags but its help leaves them out: {missing:?}"
    );
}

#[test]
fn every_flag_in_the_ask_help_is_one_ask_parses() {
    let parsed = flags_named_in_the_parser();
    let unknown: Vec<String> = flags_in_the_ask_help()
        .into_iter()
        .filter(|flag| !parsed.contains(flag))
        .collect();
    assert!(
        unknown.is_empty(),
        "ask help lists flags the parser does not take: {unknown:?}"
    );
}

fn usage_error(words: &[&str]) -> AskOptionsError {
    parse_options_with_stdin(&args(words), StdinSource::Tty)
        .unwrap_err()
        .error
}

#[test]
fn a_bad_max_duration_names_the_flag_and_the_value() {
    assert_eq!(
        usage_error(&["--max-duration", "abc", "hi"]),
        AskOptionsError::InvalidAskArgs(
            "--max-duration: expected a whole number of seconds above 0, got \"abc\"".to_owned()
        )
    );
}

#[test]
fn an_unknown_flag_is_named() {
    assert_eq!(
        usage_error(&["--bogus", "hi"]),
        AskOptionsError::InvalidAskArgs("unknown flag --bogus".to_owned())
    );
}

#[test]
fn an_unknown_flag_is_named_without_its_value() {
    let err = usage_error(&["--api-key=s3cret", "hi"]);
    assert_eq!(
        err,
        AskOptionsError::InvalidAskArgs("unknown flag --api-key".to_owned())
    );
}

#[test]
fn a_refused_config_value_is_not_echoed() {
    let err = usage_error(&["--config", "not_a_setting=s3cret", "hi"]);
    let AskOptionsError::InvalidAskArgs(message) = err else {
        panic!("expected a usage error, got {err:?}");
    };
    assert!(message.starts_with("--config"), "{message}");
    assert!(!message.contains("s3cret"), "{message}");
}

#[test]
fn two_permission_flags_name_both() {
    assert_eq!(
        usage_error(&["--auto", "--yolo", "hi"]),
        AskOptionsError::InvalidAskArgs("--auto and --yolo cannot be used together".to_owned())
    );
    assert_eq!(
        usage_error(&["--permission-mode=ask", "--full-access", "hi"]),
        AskOptionsError::InvalidAskArgs("--permission-mode and --full-access cannot be used together".to_owned())
    );
    assert_eq!(
        usage_error(&["--auto", "--auto", "hi"]),
        AskOptionsError::InvalidAskArgs("--auto can be given only once".to_owned())
    );
}

#[test]
fn an_image_flag_with_no_path_says_it_needs_a_path() {
    assert_eq!(
        usage_error(&["--image"]),
        AskOptionsError::MissingFlagValue("--image needs a path".to_owned())
    );
}

#[test]
fn a_flag_with_no_value_says_which_flag() {
    assert_eq!(
        usage_error(&["--model"]),
        AskOptionsError::InvalidAskArgs("--model needs a value".to_owned())
    );
}
