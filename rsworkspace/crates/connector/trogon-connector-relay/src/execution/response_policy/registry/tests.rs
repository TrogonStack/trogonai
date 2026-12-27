#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::*;
use crate::execution::response_policy::{LINEAR_RESPONSE_POLICY_BYTES, ResponsePolicyError as Error};
use trogonai_proto::connections::catalog::v1alpha1::ResponsePolicyId;
use trogonai_proto::connections::types::v1alpha1::Digest;

const EXAMPLE: &[u8] = include_bytes!("example.json");
const INDEX: &str = r#"[{
    "required_host":"api.example.invalid",
    "policy_id":"example-json-v1",
    "sha256":"l28DPvayooT+IDzJNlCuULzLowhBPcvz5Rpg7weY7U4=",
    "request_path":"/v2/query",
    "response_media_types":["application/json"],
    "max_json_depth":8
}]"#;
static EXAMPLES: LazyLock<Registry> = LazyLock::new(|| Registry::load(INDEX).unwrap());

fn example_reference() -> ResponsePolicyRef {
    ResponsePolicyRef {
        policy_id: ResponsePolicyId {
            value: "example-json-v1".into(),
        }
        .into(),
        policy_digest: Digest {
            algorithm: "sha256".into(),
            value: EXAMPLES.entries[0].sha256.to_vec(),
        }
        .into(),
    }
}

#[test]
fn second_registration_selects_its_own_path_media_and_depth() {
    let pin = example_reference();
    let policy = EXAMPLES.registered(Some(&pin), EXAMPLE).unwrap();
    assert_eq!(policy.policy_id(), "example-json-v1");
    let request = [("content-type".into(), "application/json".into())];
    policy.check_request("POST", "/v2/query", &request).unwrap();
    assert_eq!(
        policy.check_request("POST", "/graphql", &request),
        Err(Error::RequestPath)
    );
    let headers = [("content-type".into(), b"application/json".to_vec())];
    policy.check_response(200, &headers, b"{}", &[]).unwrap();
    assert_eq!(
        policy.check_response(200, &headers, br#"{"a":[[[[[[[[]]]]]]]]}"#, &[]),
        Err(Error::DepthExceeded)
    );
    let graphql = [("content-type".into(), b"application/graphql-response+json".to_vec())];
    assert_eq!(
        policy.check_response(200, &graphql, b"{}", &[]),
        Err(Error::ResponseMediaType)
    );
    assert_eq!(
        policy.check_response(200, &headers, br#"{"a":1,"a":2}"#, &[]),
        Err(Error::DuplicateMember)
    );
    let marker = b"fixture-marker";
    let body = serde_json::to_vec(&serde_json::json!({"value": BASE64_STANDARD.encode(marker)})).unwrap();
    assert!(matches!(
        policy.check_response(200, &headers, &body, &[marker]),
        Err(Error::CredentialEcho)
    ));
    assert_eq!(
        EXAMPLES.registered(Some(&pin), LINEAR_RESPONSE_POLICY_BYTES),
        Err(Error::DigestMismatch)
    );
    assert_eq!(
        ResponsePolicy::from_registration(&pin, EXAMPLE),
        Err(Error::UnknownPolicyId)
    );
}

#[test]
fn matching_constraints_still_require_every_platform_protection() {
    let policy = EXAMPLES.registered(Some(&example_reference()), EXAMPLE).unwrap();
    for (pointer, replacement) in [
        ("/response/reject_duplicate_members", serde_json::json!(false)),
        ("/response/credential_scan", serde_json::json!([])),
        ("/response/content_encoding", serde_json::json!("gzip")),
        (
            "/observations/automatic_provider_request_retries",
            serde_json::json!(true),
        ),
        ("/admission/missing_policy", serde_json::json!("ALLOW")),
        (
            "/admission/requires_registered_runtime_policy_digest",
            serde_json::json!(false),
        ),
    ] {
        let mut document: serde_json::Value = serde_json::from_slice(EXAMPLE).unwrap();
        *document.pointer_mut(pointer).unwrap() = replacement;
        assert_eq!(
            policy.validate_document(&serde_json::to_vec(&document).unwrap()),
            Err(Error::InvalidPolicyDocument)
        );
    }
}

#[test]
fn required_host_accepts_only_its_own_reviewed_policy() {
    let policy = EXAMPLES.registered(Some(&example_reference()), EXAMPLE).unwrap();
    for host in ["api.example.invalid", "API.EXAMPLE.INVALID."] {
        assert!(EXAMPLES.validate_host(host, Some(&policy)).is_ok());
        assert_eq!(EXAMPLES.validate_host(host, None), Err(Error::MissingPolicy));
        assert_eq!(
            EXAMPLES.validate_host(host, Some(&ResponsePolicy::pinned())),
            Err(Error::MissingPolicy)
        );
    }
    assert!(EXAMPLES.validate_host("unlisted.example.invalid", None).is_ok());
}

#[test]
fn registry_rejects_ambiguous_pins_and_unsupported_constraints() {
    fn entry() -> Entry {
        serde_json::from_str::<Vec<Entry>>(INDEX).unwrap().pop().unwrap()
    }

    assert!(Registry::load("[]").is_err());
    let mut same_id = entry();
    same_id.sha256 = [1; 32];
    assert!(Registry::new(vec![entry(), same_id]).is_err());
    let mut same_digest = entry();
    same_digest.policy_id = "another-id";
    assert!(Registry::new(vec![entry(), same_digest]).is_err());
    for unsupported in [
        Entry {
            max_json_depth: MAX_JSON_DEPTH + 1,
            ..entry()
        },
        Entry {
            response_media_types: vec!["text/plain"],
            ..entry()
        },
        Entry {
            request_path: "/query?variant=2",
            ..entry()
        },
        Entry {
            required_host: "https://example.invalid",
            ..entry()
        },
    ] {
        assert!(Registry::new(vec![unsupported]).is_err());
    }
}
