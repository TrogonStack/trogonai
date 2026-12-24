use super::*;

#[test]
fn an_issuer_mismatch_keeps_both_names_for_the_person_judging_it() {
    let result = AuthenticationResult::IssuerMismatch(IssuerMismatch::new(
        IssuerMismatchSource::AuthorizationMetadata,
        "https://issuer.example",
        "https://elsewhere.example",
    ));

    let AuthenticationResult::IssuerMismatch(mismatch) = &result else {
        unreachable!("the mismatch outcome keeps its mismatch");
    };
    assert_eq!(mismatch.expected, "https://issuer.example");
    assert_eq!(mismatch.returned, "https://elsewhere.example");
    assert_ne!(result, AuthenticationResult::Authenticated);
}

#[test]
fn two_spellings_of_one_server_are_filed_under_one_name() {
    assert_eq!(
        canonical_resource("HTTPS://Example.COM:443/mcp"),
        Ok(String::from("https://example.com/mcp")),
    );
    assert_eq!(
        canonical_resource("https://example.com/mcp"),
        Ok(String::from("https://example.com/mcp")),
    );
}

#[test]
fn a_port_the_scheme_does_not_imply_stays_part_of_the_name() {
    assert_eq!(
        canonical_resource("https://example.com:8443/mcp"),
        Ok(String::from("https://example.com:8443/mcp")),
    );
}

#[test]
fn a_url_naming_no_path_is_filed_under_the_root_it_means() {
    assert_eq!(
        canonical_resource("https://example.com"),
        Ok(String::from("https://example.com/")),
    );
}

#[test]
fn an_escape_in_the_path_is_resolved_before_the_name_is_kept() {
    assert_eq!(
        canonical_resource("https://example.com/a%2Fb"),
        Ok(String::from("https://example.com/a/b")),
    );
}

#[test]
fn a_path_whose_escapes_are_not_text_is_not_a_name_anything_can_be_filed_under() {
    assert_eq!(
        canonical_resource("https://example.com/%FF"),
        Err(EndpointError::Invalid),
    );
}

#[test]
fn credentials_written_into_the_url_never_reach_the_credential_store() {
    assert_eq!(
        canonical_resource("https://user:secret@example.com/mcp"),
        Err(EndpointError::Invalid),
    );
    assert_eq!(
        canonical_resource("https://example.com/mcp#section"),
        Err(EndpointError::Invalid),
    );
}

#[test]
fn a_token_is_never_filed_against_a_server_it_would_reach_in_the_clear() {
    assert_eq!(
        canonical_resource("http://127.0.0.1:8080/mcp"),
        Ok(String::from("http://127.0.0.1:8080/mcp")),
    );
    assert_eq!(
        canonical_resource("http://example.com:80/mcp"),
        Err(EndpointError::Insecure),
    );
}

#[test]
fn a_server_on_this_machine_is_recognized_only_when_it_names_its_port() {
    assert!(is_loopback_endpoint("http://localhost:3000/mcp"));
    assert!(is_loopback_endpoint("http://[::1]:3000/mcp"));
    assert!(!is_loopback_endpoint("http://localhost/mcp"));
    assert!(!is_loopback_endpoint("https://localhost:3000/mcp"));
    assert!(!is_loopback_endpoint("http://example.com:3000/mcp"));
}

#[test]
fn client_metadata_has_to_name_a_document_and_not_only_a_host() {
    assert_eq!(validate_client_metadata_url("https://example.com/client.json"), Ok(()),);
    assert_eq!(
        validate_client_metadata_url("https://example.com/"),
        Err(InvalidClientMetadataUrlError),
    );
}

#[test]
fn client_metadata_an_authorization_server_has_to_fetch_is_never_loopback() {
    assert_eq!(
        validate_client_metadata_url("http://127.0.0.1:8080/client.json"),
        Err(InvalidClientMetadataUrlError),
    );
}
