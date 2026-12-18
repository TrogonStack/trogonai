use super::*;
use crate::source::enroute::test_support::*;

const TOLERANCE: Duration = Duration::from_secs(300);

fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

fn verify_signed(signed: &Signed, body: &[u8], now: SystemTime) -> Result<(), SignatureError> {
    verify(
        SignedHeaders {
            content_digest: &signed.content_digest,
            signature_input: &signed.signature_input,
            signature: &signed.signature,
        },
        &test_endpoint(),
        &[test_key()],
        body,
        now,
        TOLERANCE,
    )
}

#[test]
fn documented_test_vector_verifies() {
    let result = verify(
        SignedHeaders {
            content_digest: VECTOR_DIGEST,
            signature_input: VECTOR_INPUT,
            signature: VECTOR_SIGNATURE,
        },
        &test_endpoint(),
        &[test_key()],
        VECTOR_BODY,
        at(TEST_NOW),
        TOLERANCE,
    );
    assert_eq!(result, Ok(()));
}

#[test]
fn test_signer_reproduces_the_documented_signature() {
    let signed = valid_signature(VECTOR_BODY);
    assert_eq!(signed.content_digest, VECTOR_DIGEST);
    assert_eq!(signed.signature_input, VECTOR_INPUT);
    assert_eq!(signed.signature, VECTOR_SIGNATURE);
}

#[test]
fn wrong_digest_for_the_body_is_rejected() {
    let signed = valid_signature(VECTOR_BODY);
    assert_eq!(
        verify_signed(&signed, b"hello!", at(TEST_NOW)),
        Err(SignatureError::DigestMismatch)
    );
}

#[test]
fn a_correctly_signed_digest_of_another_body_is_rejected() {
    let signed = sign(b"x", TEST_NOW, TEST_KEY_ID, REQUIRED_COMPONENTS, &digest_of(b"other"));
    assert_eq!(
        verify_signed(&signed, VECTOR_BODY, at(TEST_NOW)),
        Err(SignatureError::DigestMismatch)
    );
}

#[test]
fn a_tampered_digest_header_breaks_the_signature() {
    let mut signed = valid_signature(b"other");
    signed.content_digest = digest_of(VECTOR_BODY);
    signed.signature_input = valid_signature(VECTOR_BODY).signature_input;
    assert_eq!(
        verify_signed(&signed, VECTOR_BODY, at(TEST_NOW)),
        Err(SignatureError::BadSignature)
    );
}

#[test]
fn wrong_component_list_is_rejected_even_when_validly_signed() {
    for components in [
        r#""@method" "@authority" "@path""#,
        r#""@method" "@authority" "content-digest""#,
        r#""@path" "@method" "@authority" "content-digest""#,
        r#""@method" "@authority" "@path" "content-digest" "content-type""#,
    ] {
        let signed = sign(VECTOR_BODY, TEST_NOW, TEST_KEY_ID, components, &digest_of(VECTOR_BODY));
        assert_eq!(
            verify_signed(&signed, VECTOR_BODY, at(TEST_NOW)),
            Err(SignatureError::WrongComponents),
            "{components}"
        );
    }
}

#[test]
fn created_outside_the_tolerance_is_rejected_in_both_directions() {
    let signed = valid_signature(VECTOR_BODY);
    assert_eq!(verify_signed(&signed, VECTOR_BODY, at(TEST_NOW + 300)), Ok(()));
    assert_eq!(verify_signed(&signed, VECTOR_BODY, at(TEST_NOW - 300)), Ok(()));
    assert_eq!(
        verify_signed(&signed, VECTOR_BODY, at(TEST_NOW + 301)),
        Err(SignatureError::Stale)
    );
    assert_eq!(
        verify_signed(&signed, VECTOR_BODY, at(TEST_NOW - 301)),
        Err(SignatureError::Stale)
    );
}

#[test]
fn unknown_keyid_is_rejected() {
    let signed = sign(
        VECTOR_BODY,
        TEST_NOW,
        "some-other-thumbprint",
        REQUIRED_COMPONENTS,
        &digest_of(VECTOR_BODY),
    );
    assert_eq!(
        verify_signed(&signed, VECTOR_BODY, at(TEST_NOW)),
        Err(SignatureError::UnknownKey)
    );
}

#[test]
fn the_signature_base_uses_the_configured_endpoint_not_a_different_one() {
    let signed = valid_signature(VECTOR_BODY);
    let other = EnrouteEndpoint::new("https://example.com/other").unwrap();
    let result = verify(
        SignedHeaders {
            content_digest: &signed.content_digest,
            signature_input: &signed.signature_input,
            signature: &signed.signature,
        },
        &other,
        &[test_key()],
        VECTOR_BODY,
        at(TEST_NOW),
        TOLERANCE,
    );
    assert_eq!(result, Err(SignatureError::BadSignature));
}

#[test]
fn a_rotation_key_list_selects_by_keyid() {
    let other_public = ed25519_dalek::SigningKey::from_bytes(&[7; 32]).verifying_key();
    let other = EnrouteHookKey::new(base64::engine::general_purpose::STANDARD.encode(other_public.to_bytes())).unwrap();
    let signed = valid_signature(VECTOR_BODY);
    let result = verify(
        SignedHeaders {
            content_digest: &signed.content_digest,
            signature_input: &signed.signature_input,
            signature: &signed.signature,
        },
        &test_endpoint(),
        &[other, test_key()],
        VECTOR_BODY,
        at(TEST_NOW),
        TOLERANCE,
    );
    assert_eq!(result, Ok(()));
}

#[test]
fn malformed_headers_are_rejected() {
    let good = valid_signature(VECTOR_BODY);
    let check = |input: &str, signature: &str, digest: &str| {
        verify(
            SignedHeaders {
                content_digest: digest,
                signature_input: input,
                signature,
            },
            &test_endpoint(),
            &[test_key()],
            VECTOR_BODY,
            at(TEST_NOW),
            TOLERANCE,
        )
    };
    assert_eq!(
        check("garbage", &good.signature, &good.content_digest),
        Err(SignatureError::MalformedInput)
    );
    assert_eq!(
        check(
            &format!("{}, sig2=()", good.signature_input),
            &good.signature,
            &good.content_digest
        ),
        Err(SignatureError::MalformedInput)
    );
    assert_eq!(
        check(
            r#"sig1=("@method" "@authority" "@path" "content-digest");keyid="x""#,
            &good.signature,
            &good.content_digest
        ),
        Err(SignatureError::MissingCreated)
    );
    assert_eq!(
        check(
            r#"sig1=("@method" "@authority" "@path" "content-digest");created=1700000000"#,
            &good.signature,
            &good.content_digest
        ),
        Err(SignatureError::MissingKeyId)
    );
    assert_eq!(
        check(
            &format!("{};alg=\"rsa-pss-sha512\"", good.signature_input),
            &good.signature,
            &good.content_digest
        ),
        Err(SignatureError::UnsupportedAlgorithm)
    );
    assert_eq!(
        check(&good.signature_input, &good.signature, "sha-512=:AAAA:"),
        Err(SignatureError::MissingDigest)
    );
    assert_eq!(
        check(&good.signature_input, "sig2=:AAAA:", &good.content_digest),
        Err(SignatureError::MalformedSignature)
    );
    assert_eq!(
        check(&good.signature_input, "sig1=:AAAA:", &good.content_digest),
        Err(SignatureError::MalformedSignature)
    );
}

#[test]
fn a_digest_header_listing_several_algorithms_uses_the_sha256_entry() {
    let signed = valid_signature(VECTOR_BODY);
    let digest = format!("sha-512=:AAAA:, {}", signed.content_digest);
    // The header changes, so the signature over it no longer holds, but the entry is found.
    let result = verify(
        SignedHeaders {
            content_digest: &digest,
            signature_input: &signed.signature_input,
            signature: &signed.signature,
        },
        &test_endpoint(),
        &[test_key()],
        VECTOR_BODY,
        at(TEST_NOW),
        TOLERANCE,
    );
    assert_eq!(result, Err(SignatureError::BadSignature));
}
