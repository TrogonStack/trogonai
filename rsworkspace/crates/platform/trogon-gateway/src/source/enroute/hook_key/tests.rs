use super::*;
use crate::source::enroute::test_support::{TEST_KEY_ID, TEST_PUBLIC_KEY_PEM};

const DER_BASE64: &str = "MCowBQYDK2VwAyEAJrQLj5P/89iXES9+vFgrIy29clF9CC/oPPsw3c5D0bs=";

#[test]
fn pem_yields_the_documented_thumbprint() {
    let key = EnrouteHookKey::new(TEST_PUBLIC_KEY_PEM).unwrap();
    assert_eq!(key.key_id(), TEST_KEY_ID);
}

#[test]
fn der_base64_and_raw_base64_name_the_same_key() {
    let der = EnrouteHookKey::new(DER_BASE64).unwrap();
    let raw = STANDARD.decode(DER_BASE64).unwrap();
    let raw = EnrouteHookKey::new(STANDARD.encode(&raw[12..])).unwrap();
    assert_eq!(der.key_id(), TEST_KEY_ID);
    assert_eq!(raw.key_id(), TEST_KEY_ID);
}

#[test]
fn pem_with_surrounding_whitespace_and_crlf_is_accepted() {
    let padded = format!("  {}  ", TEST_PUBLIC_KEY_PEM.replace('\n', "\r\n"));
    assert_eq!(EnrouteHookKey::new(padded).unwrap().key_id(), TEST_KEY_ID);
}

#[test]
fn rejects_bad_input() {
    assert_eq!(EnrouteHookKey::new("  ").unwrap_err(), EnrouteHookKeyError::Empty);
    assert_eq!(EnrouteHookKey::new("***").unwrap_err(), EnrouteHookKeyError::NotBase64);
    assert_eq!(
        EnrouteHookKey::new("AAAA").unwrap_err(),
        EnrouteHookKeyError::NotEd25519
    );
    let truncated = TEST_PUBLIC_KEY_PEM.replace("-----END PUBLIC KEY-----", "");
    assert_eq!(
        EnrouteHookKey::new(truncated).unwrap_err(),
        EnrouteHookKeyError::NotEd25519
    );
}

#[test]
fn debug_shows_the_key_id() {
    let key = EnrouteHookKey::new(TEST_PUBLIC_KEY_PEM).unwrap();
    assert_eq!(format!("{key:?}"), format!("EnrouteHookKey({TEST_KEY_ID})"));
}
