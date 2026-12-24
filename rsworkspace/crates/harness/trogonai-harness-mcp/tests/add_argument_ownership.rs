//! Registration policy must not rewrite the server's command line.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use trogonai_harness_mcp::command_provider::{AddIntent, parse_add_intent, parse_add_request};

#[test]
fn local_server_arguments_keep_registration_flag_spellings() {
    for flag in ["--global", "--profile", "--no-login", "--project", "--workspace", "--"] {
        let tokens = ["child", "server", flag, "child-value"];
        let expected = parse_add_intent(&tokens).expect("existing local syntax");
        let actual = parse_add_request(&tokens).expect("local server arguments");
        assert_eq!(actual.intent, expected, "child flag {flag}");
        assert!(actual.login_after);
    }
}

#[test]
fn leading_registration_policy_preserves_local_child_arguments() {
    let actual =
        parse_add_request(&["--no-login", "--global", "child", "server", "--profile", "dev"]).expect("leading policy");
    assert!(!actual.login_after);
    assert_eq!(
        actual.intent,
        AddIntent::Local {
            name: "child".into(),
            command: "server".into(),
            args: vec!["--profile".into(), "dev".into()],
        }
    );
}

#[test]
fn registration_option_values_are_not_reinterpreted_as_policy_flags() {
    let tokens = [
        "--preset",
        "slack",
        "--client-id",
        "--profile",
        "--client-secret-env",
        "SLACK_SECRET",
    ];
    let expected = parse_add_intent(&tokens).expect("literal option value");
    assert_eq!(
        parse_add_request(&tokens).expect("literal option value").intent,
        expected
    );
}
