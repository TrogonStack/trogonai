use super::*;
use trogonai_harness_mcp::contract::{ProfileConfigWarning, ProfileConfigWarningCause};
use trogonai_harness_types::CredentialSource;

const AUTH_HELP: &str = "Trogonai needs access to Vercel AI Gateway. Run trogonai-agent login to sign in, trogonai-agent setup to use an API key, or set AI_GATEWAY_API_KEY.";

#[test]
fn interactive_facts_split_each_line_at_its_first_equals() {
    let facts = signed_out().with_auth_help("run a=b").interactive_facts();
    assert!(facts.contains(&("model".to_owned(), "alpha".to_owned())));
    assert!(facts.contains(&("auth_help".to_owned(), "run a=b".to_owned())));
}

fn signed_out() -> StatusSnapshot<'static> {
    StatusSnapshot::new("alpha", PermissionMode::Ask, "/tmp/trogonai")
        .with_auth_help(AUTH_HELP)
        .with_counts(3, 1, 24)
}

fn mode_id(raw: &str) -> trogonai_harness_types::ModeId {
    trogonai_harness_types::ModeId::new(raw).unwrap()
}

#[test]
fn status_modes_match_the_starting_policy_and_keep_registry_order() {
    let modes = trogonai_harness_tooling::Modes::new(
        mode_id("preferred"),
        trogonai_harness_tooling::ReadOnlyTools::none(),
        [
            trogonai_harness_tooling::Mode::new(mode_id("first"), "First").described("First description"),
            trogonai_harness_tooling::Mode::new(mode_id("auto"), "Custom auto").confirming(PermissionMode::Auto),
            trogonai_harness_tooling::Mode::new(mode_id("preferred"), "Preferred").described("Preferred description"),
        ],
    );
    for (permission, current) in [(PermissionMode::Ask, "preferred"), (PermissionMode::Auto, "auto")] {
        let snapshot = StatusSnapshot::new("alpha", permission, "/work")
            .with_modes(&modes)
            .unwrap();
        let document: serde_json::Value = serde_json::from_str(&snapshot.render_json()).unwrap();
        assert_eq!(document["permission_mode"], permission.label());
        assert_eq!(document["mode"], current);
        assert_eq!(
            document["modes"],
            serde_json::json!([
                {"id":"first", "name":"First", "description":"First description"},
                {"id":"auto", "name":"Custom auto", "description":""},
                {"id":"preferred", "name":"Preferred", "description":"Preferred description"},
            ])
        );
        let text = snapshot.render_text();
        assert!(text.contains(&format!("[status] mode={current}\n")));
        assert!(text.contains("[status] mode_option=first name=First description=First description\n[status] mode_option=auto name=Custom auto description=\n[status] mode_option=preferred name=Preferred description=Preferred description\n"));
        assert!(
            snapshot
                .render_interactive_body()
                .contains(&format!("mode={current}\n"))
        );
        assert!(!snapshot.render_interactive_body().ends_with('\n'));
    }
}

#[test]
fn absent_or_empty_mode_registries_preserve_existing_status_bytes() {
    for modes in [
        trogonai_harness_tooling::Modes::default(),
        trogonai_harness_tooling::Modes::new(mode_id("missing"), trogonai_harness_tooling::ReadOnlyTools::none(), []),
    ] {
        let without = signed_out();
        let empty = signed_out().with_modes(&modes).unwrap();
        assert_eq!(without.render_text(), empty.render_text());
        assert_eq!(without.render_json(), empty.render_json());
        assert_eq!(without.render_interactive_body(), empty.render_interactive_body());
        let document: serde_json::Value = serde_json::from_str(&empty.render_json()).unwrap();
        assert!(document.get("mode").is_none());
        assert!(document.get("modes").is_none());
    }
}

#[test]
fn a_status_refuses_to_claim_a_mode_that_changes_the_startup_policy() {
    let modes = trogonai_harness_tooling::Modes::new(
        mode_id("auto"),
        trogonai_harness_tooling::ReadOnlyTools::none(),
        [trogonai_harness_tooling::Mode::new(mode_id("auto"), "Auto").confirming(PermissionMode::Auto)],
    );
    assert_eq!(
        signed_out().with_modes(&modes).unwrap_err(),
        trogonai_harness_tooling::modes::UnrepresentedPermissionError(PermissionMode::Ask)
    );
}

#[test]
fn mode_metadata_round_trips_in_json_and_cannot_inject_terminal_lines() {
    let id = "review\"\\\n\u{1b}[31m";
    let name = "Review \"carefully\"\n\u{1b}[31m";
    let description = "Paths \\ and tabs\t, carriage returns\r";
    let modes = trogonai_harness_tooling::Modes::new(
        mode_id(id),
        trogonai_harness_tooling::ReadOnlyTools::none(),
        [trogonai_harness_tooling::Mode::new(mode_id(id), name).described(description)],
    );
    let snapshot = signed_out().with_modes(&modes).unwrap();
    let document: serde_json::Value = serde_json::from_str(&snapshot.render_json()).unwrap();
    assert_eq!(document["mode"], id);
    assert_eq!(document["modes"][0]["id"], id);
    assert_eq!(document["modes"][0]["name"], name);
    assert_eq!(document["modes"][0]["description"], description);
    for text in [snapshot.render_text(), snapshot.render_interactive_body()] {
        assert!(!text.contains('\u{1b}'));
        assert!(!text.contains('\r'));
        assert!(!text.contains('\t'));
        assert!(text.contains("Review \"carefully\"\\x0a\\x1b[31m"));
    }
}

#[test]
fn resolved_effort_follows_model_origin_in_text_json_and_interactive_status() {
    for label in ["auto", "xhigh"] {
        let snapshot = signed_out()
            .with_model_origin(ModelOrigin::Settings)
            .with_effort(label.parse().unwrap());
        assert!(snapshot.render_text().starts_with(&format!(
            "[status] model=alpha\n[status] model_origin=settings\n[status] effort={label}\n"
        )));
        assert!(snapshot.render_json().starts_with(&format!(
            "{{\"kind\":\"status\",\"model\":\"alpha\",\"model_origin\":\"settings\",\"effort\":\"{label}\","
        )));
        let body = snapshot.render_interactive_body();
        assert!(body.starts_with(&format!("model=alpha\nmodel_origin=settings\neffort={label}\n")));
        assert!(!body.ends_with('\n'));
        assert!(snapshot.render_text().ends_with('\n'));
        assert!(!snapshot.render_text().ends_with("\n\n"));
        assert!(!snapshot.render_json().ends_with('\n'));
    }
}

#[test]
fn unresolved_effort_preserves_existing_status_output() {
    assert!(!signed_out().render_text().contains("effort="));
    assert!(!signed_out().render_interactive_body().contains("effort="));
    let document: serde_json::Value = serde_json::from_str(&signed_out().render_json()).unwrap();
    assert!(document.get("effort").is_none());
}

#[test]
fn the_lines_a_shell_reads_are_the_same_facts_in_the_same_order_every_time() {
    assert_eq!(
        signed_out().render(OutputFormat::Text),
        "[status] model=alpha\n\
             [status] update_channel=stable\n\
             [status] build_channel=stable\n\
             [status] auth=missing\n\
             [status] auth_refreshable=false\n\
             [status] auth_help=Trogonai needs access to Vercel AI Gateway. Run trogonai-agent login to sign in, trogonai-agent setup to use an API key, or set AI_GATEWAY_API_KEY.\n\
             [status] permission_mode=ask\n\
             [status] workspace=/tmp/trogonai\n\
             [status] history_turns=3\n\
             [status] session_permission_grants=1\n\
             [status] agent_step_limit=24\n"
    );
}

#[test]
fn the_document_a_json_caller_reads_says_the_same_thing() {
    assert_eq!(
        signed_out().render(OutputFormat::Json),
        r#"{"kind":"status","model":"alpha","update_channel":"stable","build_channel":"stable","build_revision":"","auth":"missing","auth_refreshable":false,"auth_help":"Trogonai needs access to Vercel AI Gateway. Run trogonai-agent login to sign in, trogonai-agent setup to use an API key, or set AI_GATEWAY_API_KEY.","permission_mode":"ask","workspace":"/tmp/trogonai","history_turns":3,"session_permission_grants":1,"agent_step_limit":24}"#
    );
}

#[test]
fn the_team_a_credential_named_is_reported_beside_the_source_that_named_it() {
    let snapshot = StatusSnapshot::new("alpha", PermissionMode::Ask, "/tmp/trogonai")
        .with_auth(AuthStatus::from_source(CredentialSource::TrogonaiLogin).with_team("rust-example-team"))
        .with_counts(0, 0, 24);

    assert_eq!(
        snapshot.render_text(),
        "[status] model=alpha\n\
             [status] update_channel=stable\n\
             [status] build_channel=stable\n\
             [status] auth=trogonai-agent login\n\
             [status] auth_refreshable=true\n\
             [status] team=rust-example-team\n\
             [status] permission_mode=ask\n\
             [status] workspace=/tmp/trogonai\n\
             [status] history_turns=0\n\
             [status] session_permission_grants=0\n\
             [status] agent_step_limit=24\n"
    );
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"status","model":"alpha","update_channel":"stable","build_channel":"stable","build_revision":"","auth":"trogonai-agent login","auth_refreshable":true,"team":"rust-example-team","permission_mode":"ask","workspace":"/tmp/trogonai","history_turns":0,"session_permission_grants":0,"agent_step_limit":24}"#
    );
}

#[test]
fn a_config_file_that_failed_to_load_is_reported_to_a_shell_but_not_into_an_open_session() {
    let snapshot = StatusSnapshot::new("alpha", PermissionMode::Ask, "/tmp/trogonai")
        .with_mcp_config_error("McpConfigInvalidJson")
        .with_counts(0, 0, 24);

    assert!(
        snapshot
            .render_text()
            .contains("[status] mcp_config_error=McpConfigInvalidJson\n")
    );
    assert!(
        snapshot
            .render_json()
            .contains(r#""mcp_config_error":"McpConfigInvalidJson""#)
    );
    assert!(!snapshot.render_interactive_body().contains("mcp_config_error"));
}

#[test]
fn an_open_session_is_handed_the_facts_without_the_prefix_or_a_trailing_newline() {
    let body = signed_out().render_interactive_body();

    assert!(body.starts_with("model=alpha\n"));
    assert!(!body.contains("[status]"));
    assert!(body.ends_with("agent_step_limit=24"));
}

#[test]
fn a_build_nobody_stamped_a_revision_on_says_nothing_about_one() {
    let text = signed_out().render_text();

    assert!(!text.contains("build_revision"));
    assert!(signed_out().render_json().contains(r#""build_revision":""#));
}

#[test]
fn a_stamped_build_says_which_revision_it_came_from() {
    let snapshot = signed_out()
        .with_channels(Channel::Dev, Channel::Dev)
        .with_build_revision("abc1234");

    assert!(
        snapshot
            .render_text()
            .contains("[status] update_channel=dev\n[status] build_channel=dev\n[status] build_revision=abc1234\n")
    );
}

#[test]
fn a_credential_that_aged_out_says_so_before_it_says_whether_it_can_renew() {
    let snapshot = StatusSnapshot::new("alpha", PermissionMode::Auto, "/tmp/trogonai")
        .with_auth(AuthStatus::from_source(CredentialSource::TrogonaiLogin).expired());

    assert!(
        snapshot
            .render_text()
            .contains("[status] auth_refreshable=true\n[status] auth_expired=true\n")
    );
    assert!(
        snapshot
            .render_json()
            .contains(r#""auth_refreshable":true,"auth_expired":true"#)
    );
}

#[test]
fn a_credential_that_answered_says_nothing_about_having_aged_out() {
    let snapshot = StatusSnapshot::new("alpha", PermissionMode::Auto, "/tmp/trogonai")
        .with_auth(AuthStatus::from_source(CredentialSource::TrogonaiLogin));

    assert!(!snapshot.render_text().contains("auth_expired"));
    assert!(!snapshot.render_json().contains("auth_expired"));
}

#[test]
fn the_mode_a_status_reports_is_the_word_a_person_reads_on_the_line() {
    for (mode, label) in [
        (PermissionMode::Ask, "ask"),
        (PermissionMode::Auto, "auto"),
        (PermissionMode::Yolo, "full access"),
    ] {
        let snapshot = StatusSnapshot::new("alpha", mode, "/tmp/trogonai");
        assert!(
            snapshot
                .render_text()
                .contains(&format!("[status] permission_mode={label}\n"))
        );
    }
}

#[test]
fn where_the_model_came_from_follows_the_model() {
    let snapshot = StatusSnapshot::new("gpt-5.4", PermissionMode::Auto, "/tmp/trogonai")
        .with_model_origin(ModelOrigin::Environment)
        .with_provider(trogonai_harness_types::provider::ProviderId::Codex)
        .with_counts(0, 0, 24);

    assert!(
        snapshot
            .render_text()
            .starts_with("[status] model=gpt-5.4\n[status] model_origin=TROGONAI_AGENT_MODEL\n")
    );
    assert!(
        snapshot
            .render_json()
            .starts_with(r#"{"kind":"status","model":"gpt-5.4","model_origin":"TROGONAI_AGENT_MODEL","#)
    );
    assert!(!signed_out().render_json().contains("model_origin"));
}

#[test]
fn a_non_gateway_route_is_named_as_the_model_source_and_lists_connected_providers() {
    let snapshot = StatusSnapshot::new("gpt-5.4", PermissionMode::Auto, "/tmp/trogonai")
        .with_provider(trogonai_harness_types::provider::ProviderId::Codex)
        .with_auth(
            AuthStatus::from_source(CredentialSource::ChatgptSubscription).with_connection_flags(true, true, false),
        );

    assert!(snapshot.render_text().contains("model_source=Codex subscription\n"));
    assert!(
        snapshot
            .render_text()
            .contains("connected_providers=Vercel AI Gateway, Codex\n")
    );
    assert!(
        snapshot
            .render_json()
            .contains(r#""model_source":"Codex subscription""#)
    );
    assert!(
        snapshot
            .render_json()
            .contains(r#""connected_providers":["vercel-ai-gateway","codex"]"#)
    );
}

#[test]
fn an_mcp_config_warning_is_reported_to_a_shell_and_a_document_but_not_into_an_open_session() {
    let warning = ProfileConfigWarning::new(ProfileConfigWarningCause::SuspiciousServerKey, Some("MCP-Servers"), 1);
    let snapshot =
        StatusSnapshot::new("rust-model", PermissionMode::Ask, "/tmp/project").with_mcp_config_warning(&warning);

    assert!(
        snapshot
            .render_text()
            .contains("[status] mcp_config_warning=suspicious_server_key key=MCP-Servers additional_matches=1\n")
    );
    assert!(snapshot.render_json().contains("\"mcp_config_warning\":{"));
    assert!(snapshot.render_json().contains("\"key\":\"MCP-Servers\""));
    assert!(!snapshot.render_interactive_body().contains("mcp_config_warning"));
}
