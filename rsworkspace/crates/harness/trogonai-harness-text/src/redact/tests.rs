use super::*;

fn redacted(raw: &str) -> String {
    DisplayUrl::redacted(raw).into_string()
}

#[test]
fn userinfo_and_credential_query_values_are_masked() {
    assert_eq!(
        redacted(
            "https://user:pass@example.com/docs?safe=ok&token=abc123&X-Amz-%43redential=credential-value&X-Amz-Signature=signature-value"
        ),
        "https://[redacted]@example.com/docs?safe=ok&token=[redacted]&X-Amz-%43redential=[redacted]&X-Amz-Signature=[redacted]"
    );
}

#[test]
fn a_benign_key_containing_sig_survives() {
    assert_eq!(
        redacted("https://example.com/docs?design=blue&sig=secret"),
        "https://example.com/docs?design=blue&sig=[redacted]"
    );
}

#[test]
fn a_url_without_a_query_is_unchanged() {
    assert_eq!(
        redacted("https://example.com/docs/page"),
        "https://example.com/docs/page"
    );
}

#[test]
fn a_fragment_survives_the_query_walk() {
    assert_eq!(
        redacted("https://example.com/p?token=abc#section"),
        "https://example.com/p?token=[redacted]#section"
    );
}

#[test]
fn a_bare_path_with_a_query_is_still_redacted() {
    assert_eq!(redacted("/api?api_key=abc&page=2"), "/api?api_key=[redacted]&page=2");
}

#[test]
fn a_valueless_key_is_left_as_is() {
    assert_eq!(
        redacted("https://example.com/p?token&x=1"),
        "https://example.com/p?token&x=1"
    );
}

#[test]
fn a_scheme_inside_a_path_does_not_disable_query_redaction() {
    assert_eq!(
        redacted("/redirect?to=https://x&token=secret"),
        "/redirect?to=https://x&token=[redacted]"
    );
}

#[test]
fn a_fragment_does_not_bleed_into_a_query_value() {
    assert_eq!(
        redacted("https://example.com/p?a=1#x&y=2"),
        "https://example.com/p?a=1#x&y=2"
    );
}

#[test]
fn the_last_at_ends_the_userinfo() {
    assert_eq!(
        redacted("https://user:p@ss@example.com/x"),
        "https://[redacted]@example.com/x"
    );
}

#[test]
fn a_host_only_authority_is_untouched() {
    assert_eq!(
        redacted("postgres://db.internal:5432/app"),
        "postgres://db.internal:5432/app"
    );
}
