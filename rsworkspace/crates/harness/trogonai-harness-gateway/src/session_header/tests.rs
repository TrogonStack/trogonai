use super::*;

#[test]
fn a_router_session_header_is_accepted() {
    let header = SessionHeader::new("x-opencode-session").expect("a header name");
    assert_eq!(header.as_str(), "x-opencode-session");
}

#[test]
fn a_header_that_would_replace_the_credential_is_refused() {
    for owned in ["authorization", "x-api-key", "user-agent", "anthropic-version"] {
        assert_eq!(
            SessionHeader::new(owned),
            Err(InvalidSessionHeaderError::Owned),
            "{owned}"
        );
    }
}

#[test]
fn a_header_name_outside_lowercase_token_bytes_is_refused() {
    let long = "x".repeat(MAX_HEADER_BYTES + 1);
    for malformed in ["", "X-Session", "x session", "x:session", "-x", "x-", long.as_str()] {
        assert_eq!(
            SessionHeader::new(malformed),
            Err(InvalidSessionHeaderError::Malformed),
            "{malformed:?}"
        );
    }
}
