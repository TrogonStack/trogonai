use super::*;
use trogonai_harness_types::CredentialSource;

fn checks() -> Vec<Check> {
    vec![
        Check::new("workspace", CheckStatus::Ok, "/tmp/trogonai is writable"),
        Check::new("sandbox", CheckStatus::Warn, "no backend on this platform"),
        Check::new("auth", CheckStatus::Fail, "no credential answered"),
    ]
}

fn signed_out(checks: &[Check]) -> DoctorSnapshot<'_> {
    DoctorSnapshot::new("/tmp/trogonai", "alpha", PermissionMode::Ask, 24).with_checks(checks)
}

#[test]
fn the_lines_a_person_reads_open_with_the_tally_and_then_the_checks() {
    let checks = checks();

    assert_eq!(
        signed_out(&checks).render(OutputFormat::Text),
        "[doctor] ok=1 warn=1 fail=1\n\
             [doctor] workspace=/tmp/trogonai\n\
             [doctor] model=alpha\n\
             [doctor] auth=missing\n\
             [doctor] auth_refreshable=false\n\
             [doctor] permission_mode=ask\n\
             [doctor] agent_step_limit=24\n\
             [ok] workspace: /tmp/trogonai is writable\n\
             [warn] sandbox: no backend on this platform\n\
             [fail] auth: no credential answered\n"
    );
}

#[test]
fn the_document_a_json_caller_reads_says_the_same_thing() {
    let checks = checks();

    assert_eq!(
        signed_out(&checks).render(OutputFormat::Json),
        r#"{"kind":"doctor","ok_count":1,"warn_count":1,"fail_count":1,"workspace":"/tmp/trogonai","model":"alpha","auth":"missing","auth_refreshable":false,"permission_mode":"ask","agent_step_limit":24,"checks":[{"name":"workspace","status":"ok","detail":"/tmp/trogonai is writable"},{"name":"sandbox","status":"warn","detail":"no backend on this platform"},{"name":"auth","status":"fail","detail":"no credential answered"}]}"#
    );
}

#[test]
fn a_run_where_nothing_was_looked_at_still_says_so_rather_than_saying_nothing() {
    let snapshot = DoctorSnapshot::new("/tmp/trogonai", "alpha", PermissionMode::Auto, 24);

    assert_eq!(
        snapshot.render_text(),
        "[doctor] ok=0 warn=0 fail=0\n\
             [doctor] workspace=/tmp/trogonai\n\
             [doctor] model=alpha\n\
             [doctor] auth=missing\n\
             [doctor] auth_refreshable=false\n\
             [doctor] permission_mode=auto\n\
             [doctor] agent_step_limit=24\n"
    );
    assert!(snapshot.render_json().contains(r#""checks":[]"#));
}

#[test]
fn a_credential_past_its_moment_is_reported_as_well_as_the_source_that_held_it() {
    let snapshot = DoctorSnapshot::new("/tmp/trogonai", "alpha", PermissionMode::Ask, 24).with_auth(
        AuthStatus::from_source(CredentialSource::TrogonaiLogin)
            .with_team("rust-example-team")
            .expired(),
    );

    assert!(
            snapshot
                .render_text()
                .contains("[doctor] auth=trogonai-agent login\n[doctor] auth_refreshable=true\n[doctor] auth_expired=true\n[doctor] team=rust-example-team\n")
        );
    assert!(snapshot.render_json().contains(
        r#""auth":"trogonai-agent login","auth_refreshable":true,"auth_expired":true,"team":"rust-example-team""#
    ));
}

#[test]
fn a_credential_still_good_says_nothing_about_having_aged_out() {
    let snapshot = DoctorSnapshot::new("/tmp/trogonai", "alpha", PermissionMode::Ask, 24)
        .with_auth(AuthStatus::from_source(CredentialSource::AiGatewayApiKey));

    assert!(!snapshot.render_text().contains("auth_expired"));
    assert!(!snapshot.render_json().contains("auth_expired"));
    assert!(!snapshot.render_json().contains("team"));
}

#[test]
fn the_tally_counts_every_check_and_not_just_the_first_of_each_kind() {
    let checks = vec![
        Check::new("one", CheckStatus::Ok, "fine"),
        Check::new("two", CheckStatus::Ok, "fine"),
        Check::new("three", CheckStatus::Fail, "not fine"),
        Check::new("four", CheckStatus::Fail, "not fine"),
        Check::new("five", CheckStatus::Fail, "not fine"),
    ];

    assert!(
        signed_out(&checks)
            .render_text()
            .starts_with("[doctor] ok=2 warn=0 fail=3\n")
    );
}

#[test]
fn a_non_gateway_route_is_named_as_the_model_source_in_both_renderings() {
    let snapshot = DoctorSnapshot::new("/tmp/trogonai", "alpha", PermissionMode::Ask, 24)
        .with_provider(trogonai_harness_types::provider::ProviderId::Codex);

    assert!(
        snapshot
            .render_text()
            .contains("[doctor] model_source=Codex subscription\n")
    );
    assert!(
        snapshot
            .render_json()
            .contains(r#""model_source":"Codex subscription""#)
    );
}

#[test]
fn unrestricted_mode_reads_as_full_access_in_text_and_yolo_in_json() {
    let snapshot = DoctorSnapshot::new("/tmp/trogonai", "alpha", PermissionMode::Yolo, 24);

    assert!(
        snapshot
            .render_text()
            .contains("[doctor] permission_mode=full access\n")
    );
    assert!(snapshot.render_json().contains(r#""permission_mode":"yolo""#));
}

#[test]
fn the_default_session_diagnostics_limit_matches_the_contract() {
    assert_eq!(DEFAULT_SESSION_DIAGNOSTICS_LIMIT, 64);
}

#[test]
fn a_detail_holding_something_a_document_would_not_survive_is_escaped_on_the_way_out() {
    let checks = vec![Check::new(
        "mcp",
        CheckStatus::Fail,
        "config said \"servers\": not an object",
    )];

    assert!(
        signed_out(&checks)
            .render_json()
            .contains(r#""detail":"config said \"servers\": not an object""#)
    );
}
