use super::*;

fn authority() -> TurnAuthority {
    TurnAuthority::new(
        ProviderId::Gateway,
        ModelId::new("anthropic/claude-sonnet-4").expect("a model name"),
    )
}

#[test]
fn a_route_is_the_provider_model_and_optional_credential() {
    let parsed = parse_turn_authority(&turn_authority_json(&authority())).expect("a route");
    assert_eq!(parsed, authority());
}

#[test]
fn an_identity_without_a_source_is_not_a_route() {
    let mut stored = turn_authority_json(&authority());
    stored["credential_identity"] =
        Value::String("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into());
    assert_eq!(parse_turn_authority(&stored), Err(SessionFormatError::Malformed));
}

#[test]
fn historical_host_managed_label_is_refused_and_the_bound_token_fails_the_extended_parser() {
    let identity = CredentialAuthority::derive_host_provider(trogonai_harness_types::HostProviderBinding::new(
        ContentHash::of(b"admitted-host"),
    ));
    let mut historical = turn_authority_json(&authority());
    historical["credential_source"] = Value::String("host_managed".into());
    historical["credential_identity"] = Value::String(identity.digest().to_string());
    assert_eq!(
        parse_checkpoint_turn_authority(&historical),
        Err(SessionFormatError::Malformed)
    );
    assert_eq!(
        parse_extended_turn_authority(&historical),
        Err(SessionFormatError::Malformed)
    );

    let mut current = authority();
    current.credential_source = Some(CredentialSource::HostManaged);
    current.credential_identity = Some(identity);
    let encoded = checkpoint_turn_authority_json(&current);
    assert_eq!(
        encoded["credential_source"],
        Value::String("host_managed_bound_v1".into())
    );
    assert_eq!(
        parse_extended_turn_authority(&encoded),
        Err(SessionFormatError::Malformed)
    );
    assert_eq!(
        parse_checkpoint_turn_authority(&encoded).expect("current checkpoint"),
        current
    );
}

#[test]
fn an_identity_must_be_lowercase_canonical_hex() {
    let mut stored = turn_authority_json(&authority());
    stored["credential_source"] = Value::String("trogonai_login".into());
    stored["credential_identity"] =
        Value::String("E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855".into());
    assert_eq!(parse_turn_authority(&stored), Err(SessionFormatError::Malformed));
}
