use trogonai_harness_host::MapEnvironment;

use super::*;

const RECORD: &str = concat!(
    r#"{"version":1,"issuer":"https://vercel.com","client_id":"client","#,
    r#""access_token":"access","refresh_token":"refresh","expires_at_ms":1,"#,
    r#""scope":"openid offline_access","token_type":"Bearer","#,
    r#""team_slug":"team-slug","team_id":"team-id"}"#,
);

fn session() -> Session {
    Session {
        issuer: ISSUER.to_owned(),
        client_id: "client".to_owned(),
        access_token: Credential::new("access").expect("a non-empty token"),
        refresh_token: Credential::new("refresh").expect("a non-empty token"),
        expires_at: UnixMillis::new(1),
        scope: "openid offline_access".to_owned(),
        token_type: "Bearer".to_owned(),
        team_slug: Some("team-slug".to_owned()),
        team_id: Some("team-id".to_owned()),
    }
}

#[test]
fn a_record_is_written_in_the_order_and_shape_the_contract_writes() {
    let encoded = session().encode();
    assert_eq!(encoded.expose_text(), format!("{RECORD}\n"));
}

#[test]
fn a_record_survives_being_written_and_read_back() {
    let encoded = session().encode();
    assert_eq!(
        Session::parse(encoded.expose()).expect("a record trogonai just wrote"),
        session(),
    );
}

#[test]
fn a_record_without_a_team_leaves_both_team_fields_out() {
    let mut without = session();
    without.team_slug = None;
    without.team_id = None;
    let encoded = without.encode();
    assert!(!encoded.expose_text().contains("team_"));
    assert_eq!(
        Session::parse(encoded.expose()).expect("a record trogonai just wrote"),
        without,
    );
}

#[test]
fn a_team_name_holding_a_quote_is_escaped_rather_than_ending_the_string() {
    let mut awkward = session();
    awkward.team_slug = Some("a\"b\\c\nd\te".to_owned());
    let encoded = awkward.encode();
    assert!(
        encoded.expose_text().contains(r#""team_slug":"a\"b\\c\nd\te""#),
        "{}",
        encoded.expose_text(),
    );
    assert_eq!(
        Session::parse(encoded.expose()).expect("a record trogonai just wrote"),
        awkward,
    );
}

#[test]
fn a_control_byte_is_written_as_the_escape_json_requires() {
    let mut awkward = session();
    awkward.scope = "a\u{1}b".to_owned();
    let encoded = awkward.encode();
    assert!(
        encoded.expose_text().contains("\"scope\":\"a\\u0001b\""),
        "{}",
        encoded.expose_text(),
    );
    assert_eq!(
        Session::parse(encoded.expose()).expect("a record trogonai just wrote"),
        awkward,
    );
}

#[test]
fn what_is_not_a_json_object_is_not_a_session() {
    for refused in ["[]", "1", "\"text\"", "null", "", "{"] {
        assert_eq!(
            Session::parse(refused.as_bytes()),
            Err(SessionError::Malformed),
            "`{refused}` was read as a session",
        );
    }
}

#[test]
fn a_record_for_another_issuer_is_refused() {
    let foreign = RECORD.replace(ISSUER, "https://example.com");
    assert_eq!(Session::parse(foreign.as_bytes()), Err(SessionError::ForeignIssuer),);
}

#[test]
fn a_record_for_a_loopback_issuer_is_read_so_a_test_can_sign_in() {
    let local = RECORD.replace(ISSUER, "http://127.0.0.1:43123");
    let parsed = Session::parse(local.as_bytes()).expect("a loopback issuer");
    assert_eq!(parsed.issuer, "http://127.0.0.1:43123");
}

#[test]
fn a_record_of_another_version_is_refused_as_a_version_rather_than_as_junk() {
    let later = RECORD.replace("\"version\":1", "\"version\":2");
    assert_eq!(Session::parse(later.as_bytes()), Err(SessionError::UnknownVersion),);
    let fractional = RECORD.replace("\"version\":1", "\"version\":1.0");
    assert_eq!(Session::parse(fractional.as_bytes()), Err(SessionError::Malformed),);
}

#[test]
fn every_field_the_record_needs_has_to_be_a_non_empty_string() {
    for key in [
        "issuer",
        "client_id",
        "access_token",
        "refresh_token",
        "scope",
        "token_type",
    ] {
        let emptied = RECORD.replace(&format!("\"{key}\":\""), &format!("\"{key}\":\"\",\"unused-{key}\":\""));
        assert_eq!(
            Session::parse(emptied.as_bytes()),
            Err(SessionError::Malformed),
            "an empty `{key}` was accepted",
        );
    }
    let quoted = RECORD.replace("\"expires_at_ms\":1", "\"expires_at_ms\":\"1\"");
    assert_eq!(Session::parse(quoted.as_bytes()), Err(SessionError::Malformed),);
}

#[test]
fn a_team_field_may_be_null_but_not_empty() {
    let nulled = RECORD.replace("\"team-slug\"", "null");
    assert_eq!(
        Session::parse(nulled.as_bytes()).expect("a null team slug").team_slug,
        None,
    );
    let emptied = RECORD.replace("\"team-slug\"", "\"\"");
    assert_eq!(Session::parse(emptied.as_bytes()), Err(SessionError::Malformed),);
}

#[test]
fn a_token_about_to_expire_is_already_expired() {
    let mut about_to = session();
    about_to.expires_at = UnixMillis::new(100_000);
    assert!(about_to.expired(UnixMillis::new(50_000)));
    assert!(!about_to.expired(UnixMillis::new(1)));
    assert!(about_to.expired(UnixMillis::new(i64::MAX)));
}

#[test]
fn a_refresh_deadline_cannot_be_pushed_into_the_future_by_underflow() {
    assert_eq!(refresh_deadline(UnixMillis::new(i64::MIN)), UnixMillis::new(i64::MIN),);
}

#[test]
fn an_issuer_override_is_taken_only_when_it_stays_on_this_machine() {
    assert_eq!(issuer_url(None), Ok(ISSUER));
    assert_eq!(issuer_url(Some("http://127.0.0.1:43123")), Ok("http://127.0.0.1:43123"),);
    assert_eq!(
        issuer_url(Some("http://localhost:43123/")),
        Ok("http://localhost:43123"),
    );
    assert_eq!(issuer_url(Some("http://[::1]:43123")), Ok("http://[::1]:43123"),);
    for refused in [
        "https://example.com",
        "https://127.0.0.1:43123",
        "http://127.0.0.1:43123@evil.example",
        "http://127.0.0.1",
        "http://127.0.0.1:",
        "http://127.0.0.1:port",
        "http://example.com:43123",
        "http://127.0.0.1:43123?probe=1",
        "http://127.0.0.1:43123#fragment",
        "http://127.0.0.1:43123/callback",
        "127.0.0.1:43123",
    ] {
        assert_eq!(
            issuer_url(Some(refused)),
            Err(E2eOverrideError::Issuer),
            "`{refused}` was accepted as an issuer",
        );
    }
}

#[test]
fn an_endpoint_of_a_loopback_issuer_has_to_be_on_loopback_too() {
    assert_eq!(
        validate_e2e_endpoint("http://127.0.0.1:43123", "http://localhost:43123/oauth/token"),
        Ok(()),
    );
    assert_eq!(
        validate_e2e_endpoint("http://127.0.0.1:43123", "https://example.com/oauth/token"),
        Err(E2eOverrideError::Endpoint),
    );
}

#[test]
fn the_real_issuers_endpoints_are_whatever_its_document_says() {
    assert_eq!(validate_e2e_endpoint(ISSUER, "https://vercel.com/oauth/token"), Ok(()),);
    assert!(!is_loopback_e2e_issuer(ISSUER));
}

#[test]
fn the_configured_issuer_comes_from_the_environment_or_is_the_real_one() {
    assert_eq!(configured_issuer_url(&MapEnvironment::new()), Ok(ISSUER.to_owned()),);
    assert_eq!(
        configured_issuer_url(&MapEnvironment::new().with(E2E_ISSUER_VARIABLE, "http://localhost:43123")),
        Ok("http://localhost:43123".to_owned()),
    );
    assert_eq!(
        configured_issuer_url(&MapEnvironment::new().with(E2E_ISSUER_VARIABLE, "https://example.com")),
        Err(E2eOverrideError::Issuer),
    );
}

#[test]
fn a_client_id_from_the_environment_arrives_without_the_whitespace_around_it() {
    assert_eq!(configured_client_id(&MapEnvironment::new()), DEFAULT_CLIENT_ID,);
    assert_eq!(
        configured_client_id(&MapEnvironment::new().with(CLIENT_ID_VARIABLE, "  \t\r\n")),
        DEFAULT_CLIENT_ID,
    );
    assert_eq!(
        configured_client_id(&MapEnvironment::new().with(CLIENT_ID_VARIABLE, "cl_other\n")),
        "cl_other",
    );
}
