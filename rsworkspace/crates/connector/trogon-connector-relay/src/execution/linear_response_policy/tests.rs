#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD as BASE64_URL_SAFE_NO_PAD};
use sha2::Sha256;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::Digest;
use trogonai_connections_proto::catalog::v1alpha1::{ResponsePolicyId, ResponsePolicyRef};

use super::*;

const DEFINITION_BYTES: &[u8] =
    include_bytes!("../../../../../../../docs/public/connector-fixtures/linear-connector-definition-v1.json");
const SECRET: &[u8] = b"lin_oauth_token_123";

fn reference(id: &str, algorithm: &str, digest: Vec<u8>) -> ResponsePolicyRef {
    ResponsePolicyRef {
        policy_id: ResponsePolicyId { value: id.to_owned() }.into(),
        policy_digest: Digest {
            algorithm: algorithm.to_owned(),
            value: digest,
        }
        .into(),
    }
}

fn pinned_reference() -> ResponsePolicyRef {
    reference(
        LINEAR_RESPONSE_POLICY_ID,
        "sha256",
        LINEAR_RESPONSE_POLICY_SHA256.to_vec(),
    )
}

fn request_headers(content_type: &str) -> Vec<(String, String)> {
    vec![("content-type".to_owned(), content_type.to_owned())]
}

fn response_headers(content_type: &str) -> Vec<(String, Vec<u8>)> {
    vec![("content-type".to_owned(), content_type.as_bytes().to_vec())]
}

fn nested_object(depth: usize) -> Vec<u8> {
    let mut json = "{}".to_owned();
    for _ in 1..depth {
        json = format!("{{\"a\":{json}}}");
    }
    json.into_bytes()
}

#[test]
fn pinned_bytes_match_the_definition_id_and_digest() {
    let digest = Sha256::digest(LINEAR_RESPONSE_POLICY_BYTES);
    assert_eq!(digest.as_slice(), LINEAR_RESPONSE_POLICY_SHA256);
    assert_eq!(BASE64_STANDARD.encode(digest), LINEAR_RESPONSE_POLICY_SHA256_BASE64);

    let definition: serde_json::Value = serde_json::from_slice(DEFINITION_BYTES).unwrap();
    assert_eq!(
        definition["proxy"]["responsePolicy"]["policyId"]["value"],
        LINEAR_RESPONSE_POLICY_ID
    );
    assert_eq!(
        definition["proxy"]["responsePolicy"]["policyDigest"]["algorithm"],
        "sha256"
    );
    assert_eq!(
        definition["proxy"]["responsePolicy"]["policyDigest"]["value"],
        LINEAR_RESPONSE_POLICY_SHA256_BASE64
    );
    assert_eq!(
        LinearResponsePolicy::from_registered_bytes(LINEAR_RESPONSE_POLICY_BYTES).unwrap(),
        LinearResponsePolicy::pinned()
    );
}

#[test]
fn admission_requires_the_exact_id_and_digest() {
    assert_eq!(
        LinearResponsePolicy::resolve(Some(&pinned_reference())).unwrap(),
        LinearResponsePolicy::pinned()
    );
    assert_eq!(
        LinearResponsePolicy::resolve(None).unwrap_err(),
        LinearResponsePolicyError::MissingPolicy
    );
    assert_eq!(
        LinearResponsePolicy::resolve(Some(&reference("other-policy", "sha256", vec![0; 32]))).unwrap_err(),
        LinearResponsePolicyError::UnknownPolicyId
    );
    assert_eq!(
        LinearResponsePolicy::resolve(Some(&reference(LINEAR_RESPONSE_POLICY_ID, "sha512", vec![0; 32]))).unwrap_err(),
        LinearResponsePolicyError::InvalidPolicyDigest
    );
    assert_eq!(
        LinearResponsePolicy::resolve(Some(&reference(LINEAR_RESPONSE_POLICY_ID, "sha256", vec![0; 31]))).unwrap_err(),
        LinearResponsePolicyError::InvalidPolicyDigest
    );
    assert_eq!(
        LinearResponsePolicy::resolve(Some(&reference(LINEAR_RESPONSE_POLICY_ID, "sha256", vec![0; 32]))).unwrap_err(),
        LinearResponsePolicyError::DigestMismatch
    );
}

#[test]
fn registered_policy_bytes_are_digest_checked_before_parsing() {
    let mut tampered = LINEAR_RESPONSE_POLICY_BYTES.to_vec();
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    assert_eq!(
        LinearResponsePolicy::from_registered_bytes(&tampered).unwrap_err(),
        LinearResponsePolicyError::DigestMismatch
    );
    assert_eq!(
        LinearResponsePolicy::from_registration(&pinned_reference(), &tampered).unwrap_err(),
        LinearResponsePolicyError::DigestMismatch
    );
    assert_eq!(
        LinearResponsePolicy::from_registration(
            &reference("other-policy", "sha256", LINEAR_RESPONSE_POLICY_SHA256.to_vec()),
            LINEAR_RESPONSE_POLICY_BYTES
        )
        .unwrap_err(),
        LinearResponsePolicyError::UnknownPolicyId
    );
}

#[test]
fn request_constraints_are_exact() {
    let policy = LinearResponsePolicy::pinned();
    let headers = request_headers("application/json");
    assert!(policy.check_request("POST", "/graphql", &headers).is_ok());
    assert!(
        policy
            .check_request("POST", "/graphql", &request_headers("application/json; charset=utf-8"))
            .is_ok()
    );
    assert!(
        policy
            .check_request(
                "POST",
                "/graphql",
                &request_headers("Application/JSON; Charset=\"utf-8\"")
            )
            .is_ok()
    );

    assert_eq!(
        policy.check_request("GET", "/graphql", &headers).unwrap_err(),
        LinearResponsePolicyError::RequestMethod
    );
    assert_eq!(
        policy.check_request("post", "/graphql", &headers).unwrap_err(),
        LinearResponsePolicyError::RequestMethod
    );
    for path in ["/graphql/", "/graphql/query", "/graphql?query=1", ""] {
        assert_eq!(
            policy.check_request("POST", path, &headers).unwrap_err(),
            LinearResponsePolicyError::RequestPath
        );
    }
    for content_type in [
        "text/plain",
        "application/graphql",
        "application/json, text/plain",
        "application/json; charset=",
        "",
    ] {
        assert_eq!(
            policy
                .check_request("POST", "/graphql", &request_headers(content_type))
                .unwrap_err(),
            LinearResponsePolicyError::RequestMediaType
        );
    }
    assert_eq!(
        policy.check_request("POST", "/graphql", &[]).unwrap_err(),
        LinearResponsePolicyError::RequestMediaType
    );
    assert_eq!(
        policy
            .check_request(
                "POST",
                "/graphql",
                &[
                    ("content-type".to_owned(), "application/json".to_owned()),
                    ("Content-Type".to_owned(), "application/json".to_owned()),
                ]
            )
            .unwrap_err(),
        LinearResponsePolicyError::RequestMediaType
    );
}

#[test]
fn response_media_type_and_encoding_are_enforced() {
    let policy = LinearResponsePolicy::pinned();
    let body = br#"{"data":{"viewer":{"id":"viewer-1"}}}"#;
    for content_type in [
        "application/json",
        "application/graphql-response+json",
        "Application/GraphQL-Response+JSON; charset=utf-8",
    ] {
        assert!(
            policy
                .check_response(200, &response_headers(content_type), body, &[])
                .is_ok()
        );
    }
    for content_type in ["text/plain", "application/graphql", "application/json; charset="] {
        assert_eq!(
            policy
                .check_response(200, &response_headers(content_type), body, &[])
                .unwrap_err(),
            LinearResponsePolicyError::ResponseMediaType
        );
    }
    assert_eq!(
        policy.check_response(200, &[], body, &[]).unwrap_err(),
        LinearResponsePolicyError::ResponseMediaType
    );
    assert_eq!(
        policy
            .check_response(
                200,
                &[
                    ("content-type".to_owned(), b"application/json".to_vec()),
                    ("Content-Type".to_owned(), b"application/json".to_vec()),
                ],
                body,
                &[]
            )
            .unwrap_err(),
        LinearResponsePolicyError::ResponseMediaType
    );
    for coding in ["gzip", "identity", "br"] {
        assert_eq!(
            policy
                .check_response(
                    200,
                    &[
                        ("content-type".to_owned(), b"application/json".to_vec()),
                        ("content-encoding".to_owned(), coding.as_bytes().to_vec()),
                    ],
                    body,
                    &[]
                )
                .unwrap_err(),
            LinearResponsePolicyError::ResponseContentEncoding
        );
    }
}

#[test]
fn strict_json_rejects_duplicates_bad_roots_depth_and_trailing_data() {
    let policy = LinearResponsePolicy::pinned();
    assert!(
        policy
            .check_response(200, &response_headers("application/json"), b"{}", &[])
            .is_ok()
    );
    for root in [b"[]".as_slice(), b"null", b"true", b"1", b"\"text\""] {
        assert_eq!(
            policy
                .check_response(200, &response_headers("application/json"), root, &[])
                .unwrap_err(),
            LinearResponsePolicyError::RootNotObject
        );
    }
    for invalid in [b"".as_slice(), b"{", b"{} {}", b"{} trailing"] {
        assert_eq!(
            policy
                .check_response(200, &response_headers("application/json"), invalid, &[])
                .unwrap_err(),
            LinearResponsePolicyError::InvalidJson
        );
    }
    for duplicate in [
        br#"{"a":1,"a":2}"#.as_slice(),
        br#"{"outer":{"b":1,"b":2}}"#.as_slice(),
        br#"{"a":1,"\u0061":2}"#.as_slice(),
    ] {
        assert_eq!(
            policy
                .check_response(200, &response_headers("application/json"), duplicate, &[])
                .unwrap_err(),
            LinearResponsePolicyError::DuplicateMember
        );
    }
    assert!(
        policy
            .check_response(
                200,
                &response_headers("application/json"),
                &nested_object(LINEAR_MAX_JSON_DEPTH),
                &[]
            )
            .is_ok()
    );
    assert_eq!(
        policy
            .check_response(
                200,
                &response_headers("application/json"),
                &nested_object(LINEAR_MAX_JSON_DEPTH + 1),
                &[]
            )
            .unwrap_err(),
        LinearResponsePolicyError::DepthExceeded
    );
}

#[test]
fn credential_echo_scans_headers_and_decoded_json_strings() {
    let policy = LinearResponsePolicy::pinned();
    let literal_header = vec![
        ("content-type".to_owned(), b"application/json".to_vec()),
        (
            "x-provider-note".to_owned(),
            b"prefix lin_oauth_token_123 suffix".to_vec(),
        ),
    ];
    assert_eq!(
        policy
            .check_response(200, &literal_header, b"{}", &[SECRET])
            .unwrap_err(),
        LinearResponsePolicyError::CredentialEcho
    );

    let escaped = br#"{"x":"lin_oauth\u005ftoken\u005f123"}"#;
    assert_eq!(
        policy
            .check_response(200, &response_headers("application/json"), escaped, &[SECRET])
            .unwrap_err(),
        LinearResponsePolicyError::CredentialEcho
    );

    let key = br#"{"lin_oauth_token_123":true}"#;
    assert_eq!(
        policy
            .check_response(200, &response_headers("application/json"), key, &[SECRET])
            .unwrap_err(),
        LinearResponsePolicyError::CredentialEcho
    );

    let benign = br#"{"data":{"viewer":{"id":"viewer-1"}}}"#;
    assert!(
        policy
            .check_response(200, &response_headers("application/json"), benign, &[SECRET])
            .is_ok()
    );
}

#[test]
fn credential_echo_scans_every_published_encoding_form() {
    let policy = LinearResponsePolicy::pinned();
    let binary = [0xfb, 0xff, 0xbf, 0xef];
    let standard = BASE64_STANDARD.encode(binary);
    let url = BASE64_URL_SAFE_NO_PAD.encode(binary);
    assert_ne!(standard, url);
    assert!(standard.ends_with('='));
    assert!(!url.contains('='));

    for form in [standard, url] {
        let body = format!(r#"{{"data":{{"value":"{form}"}}}}"#);
        assert_eq!(
            policy
                .check_response(200, &response_headers("application/json"), body.as_bytes(), &[&binary])
                .unwrap_err(),
            LinearResponsePolicyError::CredentialEcho
        );
    }

    let spaced = b"lin token/+";
    let upper = b"lin%20token%2F%2B";
    let lower = b"lin%20token%2f%2b";
    for encoded in [upper.as_slice(), lower.as_slice()] {
        let headers = vec![
            ("content-type".to_owned(), b"application/json".to_vec()),
            ("x-provider-note".to_owned(), encoded.to_vec()),
        ];
        assert_eq!(
            policy.check_response(200, &headers, b"{}", &[spaced]).unwrap_err(),
            LinearResponsePolicyError::CredentialEcho
        );
        let body = format!(r#"{{"data":{{"value":"{}"}}}}"#, std::str::from_utf8(encoded).unwrap());
        assert_eq!(
            policy
                .check_response(200, &response_headers("application/json"), body.as_bytes(), &[spaced])
                .unwrap_err(),
            LinearResponsePolicyError::CredentialEcho
        );
    }
}

#[test]
fn accepted_responses_preserve_status_headers_and_raw_body_bytes() {
    let policy = LinearResponsePolicy::pinned();
    let status = 200;
    let headers = vec![
        ("content-type".to_owned(), b"application/json".to_vec()),
        ("x-request-id".to_owned(), b"req-1".to_vec()),
    ];
    let body = b"{\n  \"data\": {\"viewer\": {\"id\": \"viewer-1\"}},\n  \"extensions\": {}\n}\n".to_vec();
    let accepted = policy
        .accept_response(status, headers.clone(), body.clone(), &[SECRET])
        .unwrap();
    assert_eq!(accepted.status(), status);
    assert_eq!(accepted.headers(), headers.as_slice());
    assert_eq!(accepted.body(), body.as_slice());
    assert_eq!(accepted.into_parts(), (status, headers, body));
}

#[test]
fn provider_errors_are_observations_not_authority_changes() {
    let policy = LinearResponsePolicy::pinned();
    assert_eq!(
        policy.observe_http_status(401),
        Some(LinearProviderObservation::AuthenticationObservationOnly)
    );
    assert_eq!(
        policy.observe_http_status(403),
        Some(LinearProviderObservation::AuthorizationObservationOnly)
    );
    assert_eq!(
        policy.observe_http_status(429),
        Some(LinearProviderObservation::RateLimited)
    );
    assert_eq!(policy.observe_http_status(200), None);
    assert_eq!(
        policy.observe_graphql_error_code("RATELIMITED"),
        LinearProviderObservation::RateLimited
    );
    assert_eq!(
        policy.observe_graphql_error_code("SOMETHING_ELSE"),
        LinearProviderObservation::PreserveWithoutAuthorityInference
    );
    assert_eq!(
        policy.observe_refresh_error("invalid_grant"),
        Some(LinearProviderObservation::ReconnectRequired)
    );
    assert_eq!(policy.observe_refresh_error("invalid_client"), None);
    assert!(!policy.automatic_provider_request_retries());
    assert!(!policy.transformation_completeness_claim());
    assert!(!policy.body_sensitive_authorization());
    assert!(policy.live_provider_proof_required());
    assert_eq!(
        LinearProviderObservation::PreserveWithoutAuthorityInference.as_str(),
        "PRESERVE_WITHOUT_AUTHORITY_INFERENCE"
    );
    assert_eq!(
        CredentialScanForm::ALL.map(|form| form.as_str()),
        [
            "literal_header_values",
            "decoded_json_strings",
            "base64_standard_padded",
            "base64_url_unpadded",
            "percent_encoded_uppercase",
            "percent_encoded_lowercase",
        ]
    );
}
