use super::*;
use trogonai_harness_types::CredentialSource;

#[test]
fn a_codex_route_with_gateway_and_codex_connected_names_both_on_the_line() {
    let auth = AuthStatus::from_source(CredentialSource::ChatgptSubscription).with_connection_flags(true, true, false);

    let mut text = String::new();
    write_connected_providers_text(&mut text, &auth);
    assert_eq!(text, "Vercel AI Gateway, Codex");

    let mut json = String::new();
    write_connected_providers_json(&mut json, &auth);
    assert_eq!(json, r#"["vercel-ai-gateway","codex"]"#);
}

#[test]
fn nothing_connected_reads_as_none_in_text_and_an_empty_array_in_json() {
    let auth = AuthStatus::new()
        .with_connection_flags(false, false, false)
        .with_required_source(Some(CredentialSource::ChatgptSubscription));

    let mut text = String::new();
    write_connected_providers_text(&mut text, &auth);
    assert_eq!(text, "none");

    let mut json = String::new();
    write_connected_providers_json(&mut json, &auth);
    assert_eq!(json, "[]");
}

#[test]
fn a_configured_provider_without_a_gateway_credential_is_not_named_as_the_gateway() {
    let auth = AuthStatus::from_source(CredentialSource::Configured).with_connection_flags(false, false, false);

    let mut text = String::new();
    write_connected_providers_text(&mut text, &auth);
    assert_eq!(text, "none");

    let mut json = String::new();
    write_connected_providers_json(&mut json, &auth);
    assert_eq!(json, "[]");
}
