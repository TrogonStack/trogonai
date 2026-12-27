use super::*;

#[test]
fn content_identity_is_a_bare_sha256_hex_digest() {
    let identity = format!("sha256:{}", "a".repeat(64));
    assert!(is_content_identity(&identity));
    assert!(!is_content_identity("alpine:3.20"));
    assert!(!is_content_identity("registry:5000/repo/img:1"));
    assert!(!is_content_identity("repo/img@sha256:abcdef"));
    assert!(!is_content_identity("sha256:short"));
    assert!(!is_content_identity(&format!("sha256:{}", "A".repeat(64))));
}
